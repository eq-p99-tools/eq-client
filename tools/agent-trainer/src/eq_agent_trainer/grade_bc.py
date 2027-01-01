"""Standalone checkpoint grading CLI (`python -m eq_agent_trainer.grade_bc`).

Grades a saved BC/DAgger checkpoint on one or more held-out `.eqtraj` recordings and (optionally)
its training recordings side by side without retraining.
"""

from __future__ import annotations

import argparse
import json
import logging
from pathlib import Path
from typing import Any

import torch

from eq_agent_trainer.bc_grading import (
    BCPrePlayReport,
    format_preplay_grading_comparison,
)
from eq_agent_trainer.dataset import file_sha256
from eq_agent_trainer.ipc_server import checkpoint_featurizer
from eq_agent_trainer.model import (
    TacticalPolicyNet,
    load_policy_weights,
    unpack_policy_checkpoint_metadata,
)
from eq_agent_trainer.train_bc import (
    BCEvalMetrics,
    BCTrainConfig,
    build_window_index,
    evaluate_bc,
    load_episodes_from_paths,
    resolve_dataset_paths,
)

LOGGER = logging.getLogger(__name__)


def _refuse_trained_recordings(
    checkpoint: Path,
    heldout_paths: list[str | Path],
    train_paths: list[str | Path],
) -> None:
    """Refuse a held-out recording that the checkpoint was trained on, whatever its name.

    Compares file contents with `train_paths` and with the `config.json` that `train_bc` writes
    beside its checkpoints. Recordings carry no seed, so two runs with one seed aren't noticed.
    """
    trained = {file_sha256(path): path.name for path in resolve_dataset_paths(train_paths)}
    config = checkpoint.parent / "config.json"
    if config.is_file():
        files = json.loads(config.read_text(encoding="utf-8")).get("dataset_files", [])
        trained.update({entry["sha256"]: entry["file"] for entry in files})
    else:
        LOGGER.warning("No config.json beside %s: its training runs are unknown", checkpoint.name)
    for path in resolve_dataset_paths(heldout_paths):
        name = trained.get(file_sha256(path))
        if name is not None:
            raise ValueError(f"Held-out recording {path.name} was part of the training ({name})")


def grade_checkpoint_on_recordings(
    checkpoint_path: str | Path,
    heldout_paths: list[str | Path],
    *,
    train_paths: list[str | Path] | None = None,
    device: str = "cpu",
    batch_size: int = 32,
    burn_in: int = 32,
    train_len: int = 64,
    allow_legacy_recordings: bool = False,
) -> tuple[BCEvalMetrics, BCEvalMetrics | None]:
    """Evaluate a saved checkpoint on held-out and optional training `.eqtraj` recordings."""
    ckpt = Path(checkpoint_path)
    _refuse_trained_recordings(ckpt, heldout_paths, train_paths or [])
    raw = torch.load(ckpt, map_location="cpu", weights_only=True)
    _, _, embedded_fcfg = unpack_policy_checkpoint_metadata(raw)
    fcfg = checkpoint_featurizer(ckpt, embedded_fcfg)

    torch_device = torch.device(device if (device == "cpu" or torch.cuda.is_available()) else "cpu")
    model = TacticalPolicyNet()
    load_policy_weights(model, ckpt, map_location=torch_device)
    model.to(torch_device)
    model.eval()

    cfg = BCTrainConfig(
        burn_in=burn_in,
        train_len=train_len,
        batch_size=batch_size,
        device=str(torch_device),
        use_bf16=torch_device.type == "cuda",
        enable_tensorboard=False,
        allow_legacy_recordings=allow_legacy_recordings,
        allow_steer=fcfg.allow_steer,
    )

    heldout_eps = load_episodes_from_paths(heldout_paths, cfg, featurizer_config=fcfg)
    heldout_windows = build_window_index(
        heldout_eps, burn_in=cfg.burn_in, train_len=cfg.train_len, stride=cfg.train_len
    )
    heldout_metrics = evaluate_bc(model, heldout_eps, heldout_windows, cfg, torch_device)

    train_metrics: BCEvalMetrics | None = None
    if train_paths:
        train_eps = load_episodes_from_paths(train_paths, cfg, featurizer_config=fcfg)
        train_windows = build_window_index(
            train_eps, burn_in=cfg.burn_in, train_len=cfg.train_len, stride=cfg.train_len
        )
        train_metrics = evaluate_bc(model, train_eps, train_windows, cfg, torch_device)

    return heldout_metrics, train_metrics


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Grade a saved BC/DAgger checkpoint on held-out and optional training runs."
    )
    parser.add_argument("--checkpoint", required=True, help="Saved BC/DAgger checkpoint (.pt).")
    parser.add_argument(
        "--heldout",
        nargs="+",
        required=True,
        help="One or more held-out .eqtraj files or directories.",
    )
    parser.add_argument(
        "--train",
        nargs="+",
        default=None,
        help="Optional training .eqtraj files or directories to grade beside the held-out set.",
    )
    parser.add_argument("--output", type=Path, default=None, help="Optional JSON report path.")
    parser.add_argument("--device", choices=["cuda", "cpu"], default="cpu")
    parser.add_argument("--batch-size", type=int, default=32)
    parser.add_argument("--burn-in", type=int, default=32)
    parser.add_argument("--train-len", type=int, default=64)
    parser.add_argument(
        "--allow-legacy-recordings",
        action="store_true",
        help="Allow legacy recordings without current revision sidecars (tests/inspection only).",
    )
    return parser


def main(argv: list[str] | None = None) -> None:
    logging.basicConfig(
        level=logging.INFO, format="%(asctime)s %(levelname)s %(name)s: %(message)s"
    )
    args = build_arg_parser().parse_args(argv)
    heldout_metrics, train_metrics = grade_checkpoint_on_recordings(
        args.checkpoint,
        args.heldout,
        train_paths=args.train,
        device=args.device,
        batch_size=args.batch_size,
        burn_in=args.burn_in,
        train_len=args.train_len,
        allow_legacy_recordings=args.allow_legacy_recordings,
    )
    heldout_grade: BCPrePlayReport | None = heldout_metrics.preplay_grading
    train_grade: BCPrePlayReport | None = (
        None if train_metrics is None else train_metrics.preplay_grading
    )
    if heldout_grade is not None:
        print(format_preplay_grading_comparison(heldout_grade, train_grade))

    if args.output is not None:
        payload: dict[str, Any] = {
            "checkpoint": str(Path(args.checkpoint).name),
            "heldout": heldout_metrics.to_dict(),
            "train": None if train_metrics is None else train_metrics.to_dict(),
        }
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
