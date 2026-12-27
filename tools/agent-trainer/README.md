# eq-agent-trainer

Python/PyTorch training, evaluation, async MessagePack IPC serving, and ONNX export stack for `eq-client` Phase 1 melee agents.

See [docs/agent-architecture-spec.md](../../docs/agent-architecture-spec.md) and [docs/agent-training-spec.md](../../docs/agent-training-spec.md) for the full contract and training pipeline.

> **Private Local EQEmu Only:** All trajectory recording, training, offline evaluation, and live serving target your own private local EQEmu server only (`127.0.0.1` or private LAN). Never connect or run agents against Project 1999, TAKP, Quarm, or any public server. Never commit `.eqtraj` files, checkpoints (`.pt` / `.onnx`), logs, credentials, or local machine paths.

## Setup (Python 3.13 + PyTorch CUDA 13 via `uv`)

```powershell
cd tools/agent-trainer
uv sync --locked
```

## Verification

Run the test suite:

```powershell
uv run pytest -v
```

Run the GPU smoke check (pass `--require-blackwell` on RTX 50-series `sm_120` hardware):

```powershell
uv run python -m eq_agent_trainer.gpu_smoke --require-blackwell
```

Lint and format check:

```powershell
uv run ruff check .
```
