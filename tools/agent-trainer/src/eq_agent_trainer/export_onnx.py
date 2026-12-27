"""Stateless-step FP32 ONNX export and PyTorch parity verification (`export_onnx.py`).

Matches `docs/agent-training-spec.md` Sections 7 & 8:
- Exports `(self_vec, entities, entity_mask, group, group_mask, h_in) ->
  (locomotion_logits, steer_mean, steer_log_std, target_logits, auto_attack_logits,
   ability_logits, posture_logits, value, h_out)` in `float32` with dynamic batch dimension.
- Validates the exported graph with `onnx.checker.check_model`.
- Verifies numerical parity against PyTorch via `onnxruntime.InferenceSession` asserting
  `max_abs_diff < 1e-4` across multiple batch sizes (including empty entity/group masks).
- Measures single-agent (`B = 1`) CPU ONNX Runtime latency (`p50`/`p95`/`p99` ms).
"""

from __future__ import annotations

import argparse
import json
import time
from dataclasses import asdict, dataclass
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort
import torch

from eq_agent_trainer.constants import MAX_GROUP_MEMBERS, MAX_NEARBY_ACTORS
from eq_agent_trainer.featurizer import ENTITY_DIM, GROUP_DIM, SELF_DIM
from eq_agent_trainer.model import ModelConfig, TacticalPolicyNet, load_policy_weights

ONNX_INPUT_NAMES: tuple[str, ...] = (
    "self_vec",
    "entities",
    "entity_mask",
    "group",
    "group_mask",
    "h_in",
)
ONNX_OUTPUT_NAMES: tuple[str, ...] = (
    "locomotion_logits",
    "steer_mean",
    "steer_log_std",
    "target_logits",
    "auto_attack_logits",
    "ability_logits",
    "posture_logits",
    "value",
    "h_out",
)


@dataclass(frozen=True, slots=True)
class OnnxExportReport:
    """Verification report from ONNX export + PyTorch numerical parity check."""

    onnx_path: str
    opset_version: int
    max_abs_diff: float
    parity_passed: bool
    cpu_b1_p50_ms: float
    cpu_b1_p95_ms: float
    cpu_b1_p99_ms: float


def export_policy_to_onnx(
    model: TacticalPolicyNet,
    output_path: Path | str,
    *,
    opset_version: int = 18,
    parity_atol: float = 1e-4,
    bench_iters: int = 50,
) -> OnnxExportReport:
    """Export `TacticalPolicyNet` single-step FP32 ONNX graph and verify `< 1e-4` parity."""
    out_path = Path(output_path)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    cpu_model = TacticalPolicyNet(model.config).eval()
    cpu_model.load_state_dict({k: v.detach().cpu().float() for k, v in model.state_dict().items()})

    torch.manual_seed(0)
    bsz_export = 2
    dummy_inputs = (
        torch.randn(bsz_export, SELF_DIM, dtype=torch.float32),
        torch.randn(bsz_export, MAX_NEARBY_ACTORS, ENTITY_DIM, dtype=torch.float32),
        torch.ones(bsz_export, MAX_NEARBY_ACTORS, dtype=torch.bool),
        torch.randn(bsz_export, MAX_GROUP_MEMBERS, GROUP_DIM, dtype=torch.float32),
        torch.ones(bsz_export, MAX_GROUP_MEMBERS, dtype=torch.bool),
        cpu_model.initial_hidden(bsz_export, device="cpu", dtype=torch.float32),
    )

    dynamic_axes = {
        "self_vec": {0: "batch"},
        "entities": {0: "batch"},
        "entity_mask": {0: "batch"},
        "group": {0: "batch"},
        "group_mask": {0: "batch"},
        "h_in": {1: "batch"},
        "locomotion_logits": {0: "batch"},
        "steer_mean": {0: "batch"},
        "steer_log_std": {0: "batch"},
        "target_logits": {0: "batch"},
        "auto_attack_logits": {0: "batch"},
        "ability_logits": {0: "batch"},
        "posture_logits": {0: "batch"},
        "value": {0: "batch"},
        "h_out": {1: "batch"},
    }

    torch.onnx.export(
        cpu_model,
        dummy_inputs,
        str(out_path),
        input_names=list(ONNX_INPUT_NAMES),
        output_names=list(ONNX_OUTPUT_NAMES),
        dynamic_axes=dynamic_axes,
        opset_version=opset_version,
        do_constant_folding=True,
        dynamo=False,
    )

    onnx_model = onnx.load(str(out_path))
    onnx.checker.check_model(onnx_model)

    sess_opts = ort.SessionOptions()
    sess_opts.intra_op_num_threads = 1
    session = ort.InferenceSession(
        str(out_path), sess_options=sess_opts, providers=["CPUExecutionProvider"]
    )

    # Verify parity across B=1 (normal), B=1 (all-empty masks), and B=6 (group)
    max_diff = 0.0
    test_cases = [(1, False), (1, True), (6, False)]
    for bsz, all_empty in test_cases:
        sv = torch.randn(bsz, SELF_DIM, dtype=torch.float32)
        en = torch.randn(bsz, MAX_NEARBY_ACTORS, ENTITY_DIM, dtype=torch.float32)
        gr = torch.randn(bsz, MAX_GROUP_MEMBERS, GROUP_DIM, dtype=torch.float32)
        if all_empty:
            em = torch.zeros(bsz, MAX_NEARBY_ACTORS, dtype=torch.bool)
            gm = torch.zeros(bsz, MAX_GROUP_MEMBERS, dtype=torch.bool)
        else:
            em = torch.rand(bsz, MAX_NEARBY_ACTORS) > 0.3
            gm = torch.rand(bsz, MAX_GROUP_MEMBERS) > 0.4
        h_in = torch.randn(1, bsz, cpu_model.config.gru_hidden, dtype=torch.float32)

        with torch.no_grad():
            pt_outs = cpu_model(sv, en, em, gr, gm, h_in)

        feed = {
            "self_vec": sv.numpy(),
            "entities": en.numpy(),
            "entity_mask": em.numpy(),
            "group": gr.numpy(),
            "group_mask": gm.numpy(),
            "h_in": h_in.numpy(),
        }
        ort_outs = session.run(list(ONNX_OUTPUT_NAMES), feed)
        for pt_t, ort_arr in zip(pt_outs, ort_outs, strict=True):
            diff = float(np.max(np.abs(pt_t.numpy() - ort_arr)))
            if diff > max_diff:
                max_diff = diff

    parity_passed = max_diff < parity_atol
    if not parity_passed:
        raise RuntimeError(
            f"ONNX numerical parity failed: max_abs_diff={max_diff:.6e} >= {parity_atol:.6e}"
        )

    # Measure single-agent (B=1) CPU ONNX latency
    b1_feed = {
        "self_vec": np.zeros((1, SELF_DIM), dtype=np.float32),
        "entities": np.zeros((1, MAX_NEARBY_ACTORS, ENTITY_DIM), dtype=np.float32),
        "entity_mask": np.ones((1, MAX_NEARBY_ACTORS), dtype=np.bool_),
        "group": np.zeros((1, MAX_GROUP_MEMBERS, GROUP_DIM), dtype=np.float32),
        "group_mask": np.ones((1, MAX_GROUP_MEMBERS), dtype=np.bool_),
        "h_in": np.zeros((1, 1, cpu_model.config.gru_hidden), dtype=np.float32),
    }
    for _ in range(10):
        session.run(list(ONNX_OUTPUT_NAMES), b1_feed)
    lat_ms: list[float] = []
    for _ in range(max(1, bench_iters)):
        t0 = time.perf_counter()
        session.run(list(ONNX_OUTPUT_NAMES), b1_feed)
        lat_ms.append((time.perf_counter() - t0) * 1000.0)
    p50, p95, p99 = np.percentile(np.asarray(lat_ms, dtype=np.float64), [50.0, 95.0, 99.0])

    return OnnxExportReport(
        onnx_path=str(out_path),
        opset_version=opset_version,
        max_abs_diff=max_diff,
        parity_passed=parity_passed,
        cpu_b1_p50_ms=round(float(p50), 3),
        cpu_b1_p95_ms=round(float(p95), 3),
        cpu_b1_p99_ms=round(float(p99), 3),
    )


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description="Export TacticalPolicyNet to FP32 ONNX.")
    parser.add_argument("--checkpoint", default=None, help="Optional weights_only=True .pt path.")
    parser.add_argument("--config", default=None, help="Optional ModelConfig JSON path.")
    parser.add_argument("--output", required=True, help="Output .onnx path.")
    parser.add_argument("--opset", type=int, default=18)
    args = parser.parse_args(argv)

    cfg = ModelConfig.load_json(args.config) if args.config else ModelConfig()
    model = TacticalPolicyNet(cfg)
    if args.checkpoint is not None:
        load_policy_weights(model, args.checkpoint, map_location="cpu")

    report = export_policy_to_onnx(model, args.output, opset_version=args.opset)
    print(json.dumps(asdict(report), indent=2))


if __name__ == "__main__":
    main()
