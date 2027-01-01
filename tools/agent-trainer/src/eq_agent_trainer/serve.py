"""CLI entry point for the batched GPU MessagePack inference server (`ipc://127.0.0.1:PORT`)."""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import logging

from eq_agent_trainer.ipc_server import (
    AsyncIpcServer,
    FaultInjectionConfig,
    load_engine_from_checkpoint,
)


def build_arg_parser() -> argparse.ArgumentParser:
    """Create the CLI argument parser for `python -m eq_agent_trainer.serve`."""
    parser = argparse.ArgumentParser(
        description="Serve TacticalPolicyNet over loopback length-prefixed MessagePack IPC."
    )
    parser.add_argument(
        "--host", default="127.0.0.1", help="Loopback bind host (default 127.0.0.1)."
    )
    parser.add_argument("--port", type=int, default=7777, help="TCP port (default 7777).")
    parser.add_argument(
        "--checkpoint",
        default=None,
        help="Path to model state_dict (.pt), loaded strictly with weights_only=True.",
    )
    parser.add_argument(
        "--config",
        default=None,
        help="Optional ModelConfig JSON path matching the checkpoint.",
    )
    parser.add_argument(
        "--device",
        choices=["cuda", "cpu"],
        default="cuda",
        help="Inference device (falls back to cpu if CUDA unavailable).",
    )
    parser.add_argument(
        "--stochastic",
        action="store_true",
        help="Sample actions stochastically instead of greedy/mean decoding.",
    )
    parser.add_argument(
        "--temperature",
        type=float,
        default=1.0,
        help="Sampling temperature when --stochastic is set (< 1 lowers randomness, default 1.0).",
    )
    parser.add_argument(
        "--rollout-horizon",
        type=int,
        default=512,
        help="Number of batches between atomic rollout-boundary weight hot-swaps (default 512).",
    )
    parser.add_argument(
        "--watch-checkpoint",
        action="store_true",
        help="Poll --checkpoint mtime and hot-swap weights at rollout boundaries.",
    )

    # Fault-injection test flags
    parser.add_argument("--fault-delay-ms", type=float, default=0.0)
    parser.add_argument("--fault-drop-every", type=int, default=0)
    parser.add_argument("--fault-duplicate", action="store_true")
    parser.add_argument("--fault-stale-tick-offset", type=int, default=0)
    parser.add_argument("--fault-stale-epoch-offset", type=int, default=0)
    parser.add_argument("--fault-stale-session-offset", type=int, default=0)
    parser.add_argument("--fault-disconnect-after", type=int, default=0)
    return parser


def main(argv: list[str] | None = None) -> None:
    """Run the async loopback inference server."""
    logging.basicConfig(
        level=logging.INFO, format="%(asctime)s %(levelname)s %(name)s: %(message)s"
    )
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    if args.temperature != 1.0 and not args.stochastic:
        parser.error("--temperature != 1.0 requires --stochastic; the best guess has no sampling")
    engine = load_engine_from_checkpoint(
        args.checkpoint,
        config_path=args.config,
        device=args.device,
        deterministic=not args.stochastic,
        temperature=args.temperature,
        rollout_horizon=args.rollout_horizon,
        watch=args.watch_checkpoint,
    )
    fault_cfg = FaultInjectionConfig(
        delay_ms=args.fault_delay_ms,
        drop_every_n=args.fault_drop_every,
        duplicate_reply=args.fault_duplicate,
        stale_tick_offset=args.fault_stale_tick_offset,
        stale_epoch_offset=args.fault_stale_epoch_offset,
        stale_session_offset=args.fault_stale_session_offset,
        disconnect_after_n=args.fault_disconnect_after,
    )
    server = AsyncIpcServer(
        engine,
        host=args.host,
        port=args.port,
        fault_config=fault_cfg,
    )
    with contextlib.suppress(KeyboardInterrupt):
        asyncio.run(server.serve_forever())


if __name__ == "__main__":
    main()
