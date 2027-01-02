# eq-agent-trainer

Python/PyTorch training, evaluation, async MessagePack IPC serving, and ONNX export stack for `eq-client` Phase 1 melee agents.

See [docs/agent-architecture-spec.md](../../docs/agent-architecture-spec.md) and [docs/agent-training-spec.md](../../docs/agent-training-spec.md) for the full contract and training pipeline.

> **Server Approval & Privacy:** Local private EQEmu servers need no extra approval; connecting to previously protected servers (Project 1999, TAKP, Quarm, and public EQEmu servers) requires explicit human approval for every connection per `AGENTS.md`. Never commit `.eqtraj` files, checkpoints (`.pt` / `.onnx`), logs, credentials, or local machine paths.

## Setup (Python 3.13 + PyTorch CUDA 13 via `uv`)

```powershell
cd tools/agent-trainer
uv sync --locked
```

## Recordings with missing frames

Keep each `.eqtraj` with its [writer report](../../docs/agent-runtime.md#read-the-recording).
The trainer and inspector split every slot at each reported gap, even when ticks
are consecutive or the episode changes there. For example, `{"after_frames":4,"lost":3}`
starts a new stretch at zero-based file index 4. The three missing frames occupy no
file indices. Recurrent state and tank target matching start fresh after each gap.

Gap offsets must increase from zero or higher through at most the frame count.
Each gap must have a positive loss count. With no writer error, the gap losses
must add up to the reported total and the byte and frame counts must match exactly.
After a writer error, the total can include additional losses at the end. The file
must still contain at least the reported bytes and complete frames. The trainer
warns, ignores any partial frame, drops the last episode per session and honors
earlier gaps. These checks also apply in legacy mode.
Files without gaps retain their previous recovery rules.
Whole-trial arena comparisons require uninterrupted recordings.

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
uv run ruff format --check .
```

## Entrypoints

All commands run from `tools/agent-trainer/` via `uv run python -m ...`:

- `eq_agent_trainer.dataset <file.eqtraj> ... [--format text|json]` — Inspect recordings for integrity, revision, exclusions, velocity/stuck safety, played-recording flicker (attack, target, and movement changes the policy itself took back within 1 second, per character's alive-and-playing hour with dead/unconscious/post-death walk-back time left out, split by character and role `main_tank`/`helpers`/`all`, with built-in flicker bars [tank target >3/>8, helper target >2/>6, attack >6/>20, movement >12/>40 per character-hour, plus single-run >20 per character/kind cap] and uncounted 1-tick pause totals; a target lost to its death, a refused command, a late answer, `stunned` ticks, and a pause of at most 1 tick right after a target change or stun end that resumes the same thing don't count), and per-file/per-character training value (4+-attacker fights/seconds deduplicated by `spawn_id`, opponent choices while hit, multi-choice/switches/Assist/Taunt, retreat seconds, deaths, and lost frames).
- `eq_agent_trainer.gpu_smoke --require-blackwell` — Verify CUDA BF16 execution on Blackwell (`sm_120`).
- `eq_agent_trainer.benchmark` — Measure `p50`/`p95`/`p99` end-to-end and GPU forward latency for `B = 1, 6, 32, 64, 128`.
- `eq_agent_trainer.serve --checkpoint ... --host 127.0.0.1 --port 7777` — Async loopback MessagePack IPC policy server (`--watch-checkpoint`, `--stochastic`, `--temperature`, `--fault-injection`).
- `eq_agent_trainer.fault_test_policy --host 127.0.0.1 --port 7777 --await-session-relaunch --fault-log faults.jsonl --timing-log timings.jsonl --summary-json summary.json` — Standalone loopback-only deterministic scheduled fault-injection test policy server for 6-agent IPC soak and fault testing (zero trained weights, never the default of `serve`; `--await-session-relaunch` and `--prior-eqtraj` are mutually exclusive).
- `eq_agent_trainer.train_bc --dataset ... --run-dir runs/<name> [--group-split episode|stretch|file] [--split-file split.json] [--keep-epochs]` — Stage 1 BC & Stage 2 DAgger (`--init-checkpoint`); `--split-file` fixes explicit `select` (epoch selection) and `test` (strictly held-out) stretches with custom `start_sec`/`end_sec` bounds, counted from the recording's first frame whatever its exclude file drops (`{"version": 1, "select": [{"recording": "REC_A", "start_sec": 0, "end_sec": 60}], "test": []}`), and records recording/exclude SHA-256 hashes in `config.json`, and `--keep-epochs` additionally saves `model_epoch_NNN.pt` after every epoch (off by default). Training and validation loss leave out post-death walk-back, dead/unconscious observation ticks, and viewer-only wrong-place ticks without resetting GRU memory.
- `eq_agent_trainer.grade_bc --checkpoint model_best.pt --heldout <verdict...> [--select <epoch_pick...>] [--train <train...>] [--output grade.json]` — Standalone pre-play BC grading without retraining (8-recording split: 5 train, 1 epoch-pick `--select`, 2 verdict `--heldout` counted together; `train_bc` calls the epoch-pick run "heldout", while the verdict comes only from `grade_bc` on the two verdict runs): prints choice-only, role-split (`all`, `main_tank`, `helpers`) metrics side by side for verdict vs. training runs with both ±5-tick (0.5 s) and ±10-tick (1.0 s) event windows, leaves out the host-driven walk back to camp after a death, dead/unconscious observation ticks (`posture == "Dead"` or `unconscious == True`, never ticks before death), and wrong-place viewer ticks (only for the character seeing a group member >= 50 units from their recorded position in consecutive ticks spanning at least 1.0 s / 1,000 ms on the recording's clock, counted per viewer and per member seen, including the first second once reached, ended by a clean tick, an unseen member, a zone change, or a recording gap), and prints left-out ticks per run and by kind, results with and without them (without decides), per-run summaries with deaths alongside combined totals, and informational `auto_attack_misses_on_target_change_tick`. Checks the pre-play bars on the remaining events (tie-aware target choice `>= 90%`, min 30 events; tank target change `>= 80%`, min 15 events; Taunt ±1 s `>= 85%` with `< 20%` extra, min 20 events; hitting on/off `>= 98%` with `<= 20%` extra, min 150 events; plus informational `auto_attack_flip_streak` with no bar). If more than 10% of a run's playing ticks fall out to wrong-place or dead/unconscious masking, that run is marked unusable and `may_play` is false. Target choice and hitting (both recall and extra switches) have to hold for the tank and the helpers separately too. Each bar prints its event count and the miss/extra threshold where it fails. A bar below its minimum event count is reported as not measurable and does not stop the copy from playing (as long as at least one bar could be measured and no run is unusable; if no bar could be measured at all, `may_play` is false). When `--select` is supplied, not-measurable bars also show the combined verdict + epoch-pick share marked `"not a clean measure"`; the JSON block `verdict_plus_select_not_a_clean_measure` carries its own `may_play` and `bars_passed`, but only the ones under `heldout` count for the verdict. A verdict recording that was part of training or `--select` is refused by its content, also through the `config.json` beside the checkpoint. Recordings carry no seed, so give epoch-pick and verdict runs their own.
- `eq_agent_trainer.train_ppo --init-checkpoint ... --run-dir runs/<name> [--no-learn] [--deterministic | --temperature <T>]` — Stage 3 decoupled Actor/Learner async PPO (`--temperature`, default `1.0`, lowers sampling randomness when `< 1.0`, is recorded in `report.json`, and is refused while learning or combined with `--deterministic`).
- `eq_agent_trainer.eval_arena --benchmark <name> --candidate ... --baseline ... --output eval_report.json` — Multi-run (`>= 5` trials) bootstrap-CI KPI evaluator.
- `eq_agent_trainer.export_onnx --checkpoint ... --output policy.onnx` — Stateless-step FP32 ONNX export with `< 1e-4` parity check and CPU latency measurement.

## Comparing a fixed policy with learning

Run one trainer per host run. The default still samples and learns.
Add `--no-learn` to sample without updates, or add both `--no-learn`
and `--deterministic` to use the same best guess as `serve`. Learning
rejects deterministic actions. Frozen runs use the checkpoint's weights
and version directly, including its steering spread. They never watch or
write a live checkpoint. They compute rewards and check fallback masks
at each rollout boundary, then discard the segment.

For a scored run, pass a fresh path to the headless host's `--run-report`
and give the same path to the trainer. For example, the trainer command
for a fixed best guess is

```console
uv run python -m eq_agent_trainer.train_ppo --init-checkpoint model.pt --run-dir runs/fixed --no-learn --deterministic --host-report runs/fixed/host.json
```

Give the host a fresh path for `--run-report`. The trainer refuses a
pre-existing report. With `--host-report` the
trainer exits once that file is published and all clients disconnect.
Without it, stop the trainer with Ctrl+C. The trainer
writes `report.json` in the run directory. A kept rollout has at least
one valid transition. Dropped counts distinguish stale versions, fully
masked segments and segments still waiting for an update at shutdown.
The report counts mismatched terminal rows separately in
`rollouts.mismatched_terminals`. Invalid host data includes a `host_error`.
The reward sum covers all transitions evaluated for fallback, including
masked ones. Model share is timely model decisions divided by completed
host decisions, including the heuristic slots and fallback intervals.

The host supplies the group clock and per-slot measurements. Hourly
experience is the sum of positive changes across slots per elapsed hour
in bar units (330 per level). One missing slot's experience makes the
group rate unknown. Recovery times are milliseconds from death to the
next damaging outgoing melee hit, or null if unseen. Missing or invalid
host data leaves the corresponding measurements null. Nothing from
this file is an input to the model.
