# Agent Training Spec (Fast Tactical Model on Local GPU)

[Documentation index](README.md) · [Architecture](../ARCHITECTURE.md)

> **Companion Spec:** This document pairs with the **Agent Control Architecture Spec** (`docs/agent-architecture-spec.md`, introduced in PR #1718). That spec defines the Rust runtime (`eq-client-agent`, multi-session `ma-headless`, `.eqtraj` recorder, and batched loopback IPC). **This spec defines the Python/PyTorch training, evaluation, and GPU inference stack** to train the fast **Tier 1** tactical model.
>
> **Phase 1 Goal:** Train a small, fast, **goal-conditioned melee combat policy** (`pi(AgentIntent | AgentObservation, GoalDirective)`) for both **solo** and **group** melee play (`Solo`, `MainTank`, `MeleeDps`, `Puller`) running at **10 Hz** with **<2 ms batched inference for 64–128 concurrent agents** on a single 32 GB consumer GPU.
>
> **Deferred to Phase 2+:** Looting, trading, spellcasting, and fine-tuning the Tier 2 strategic/social LLM planner.

---

## 1. System Boundary & Hardware Baseline

### Where Training Code Lives
Keep all ML/Python code isolated from the Rust Cargo workspace so normal Rust builds and CI stay untouched:
- **Directory:** `tools/agent-trainer/` (standalone Python package with `pyproject.toml`, `pytest`, and `.gitignore` rules excluding `.eqtraj` datasets, checkpoints, and TensorBoard logs).
- **Never commit:** Trained weights (`.pt`, `.onnx`), `.eqtraj` trajectory captures, local EQEmu configs, credentials, or logs.

### Target GPU Environment (RTX 5090 / Blackwell 32 GB VRAM)
- **OS:** Windows 11 or Linux running alongside the local EverQuest installation, a private EQEmu test server, and the multi-session Rust headless runner (`ma-headless`).
- **Python & CUDA:** Python 3.12, **PyTorch 2.7+ with CUDA 12.8+ (`cu128`)** so Blackwell (`sm_120`) kernels execute natively without JIT fallback.
- **Core dependencies:** `torch`, `msgpack`, `numpy`, `zstandard`, `onnx`, `onnxruntime` (or `onnxruntime-gpu`), `tensorboard`, `pytest`.
- **Precision:** Use `bfloat16` autocast during training and inference on Blackwell; export ONNX in `float32` (plus optional `float16` validation) for portable CPU/GPU deployment.

---

## 2. Exact Observation Featurization (`AgentObservation` -> Tensors)

The Rust runtime delivers `AgentObservation` (`OBS_SCHEMA_VERSION = 1`) over `.eqtraj` files and `TickBatch` IPC frames.

**Strict Generalization Rule:** **Zero raw strings** (zone names, mob names, player names) and **zero raw world `(x, y)` coordinates** enter the Tier 1 neural network. Every spatial feature must be **egocentric (player-relative)** and **scale-normalized** so one trained melee model generalizes across every EQ zone and camp.

### A. Self + Goal Vector (`self_vec`: `[B, D_self]`)
All continuous values clipped to `[-5.0, 5.0]` after normalization; missing `Option<T>` values set to `0.0` paired with an explicit `*_known` binary flag (`0.0` / `1.0`):

| Group | Features | Encoding |
| --- | --- | --- |
| Vitals & status | `hp_pct / 100`, `endurance_pct / 100` (+ known), `auto_attack_on`, `stunned`, `unconscious`, `stuck` | Continuous + binary flags |
| Self motion | Local forward speed, local right speed, vertical speed (`vel` rotated into self heading frame, `/ 50.0`), `sin(heading_rad)`, `cos(heading_rad)` | Continuous |
| Identity & posture | `posture` (5-way one-hot), `class_id` (16-way one-hot or learned 8-d embedding) | Categorical |
| Active `GoalDirective` | Directive kind (7-way one-hot), `CombatRole` (4-way one-hot), goal-relative distance (`/ 100`), `sin(goal_bearing)`, `cos(goal_bearing)`, `goal_delta_z / 20`, `goal_radius / 50`, `rest_target_hp / 100` | Categorical + egocentric continuous |
| Melee abilities | Fixed table of Phase 1 melee skills (`Kick`, `Bash`, `Slam`, `Taunt`, `Disarm`, `BindWound`, `RoundKick`, `FlyingKick`, `Backstab`): per slot `[has_skill, ready, clamp(remaining_ms / 10000, 0, 1)]` | Fixed-slot vector (`9 * 3 = 27` floats) |
| Local nav hints | `navmesh_ready`, `target_reachable` (+ known), `target_los` (+ known), `clearance_rays[8] / 50.0` | Flags + 8 normalized rays |
| Rolling `EventRing` summary | 1.0 s and 5.0 s decaying counters: `dmg_dealt`, `dmg_taken`, `too_far_err`, `cannot_see_err`, `not_standing_err`, `ability_not_ready_err`, `killed_target_recent` | Log-scaled (`log1p(x)`) |

### B. Entity Set Tensor (`entities`: `[B, 24, D_ent]` + `entity_mask`: `[B, 24]`)
Populate up to `MAX_NEARBY_ACTORS = 24` slots (ensure the current `target`, if any, is always present and marked with `is_current_target = 1.0`):

| Feature | Encoding |
| --- | --- |
| Identity & role flags | `kind` (4-way one-hot: `Npc`, `Player`, `NpcCorpse`, `PlayerCorpse`), `is_current_target`, `is_group_member`, `is_goal_subject` (matches `EngageTarget` / `AssistMember` / `FollowMember` spawn ID) |
| Egocentric geometry | `distance / 100.0`, `log1p(distance) / 5.0`, `delta_z / 20.0`, `sin(rel_bearing)`, `cos(rel_bearing)`, `sin(target_facing_rel)`, `cos(target_facing_rel)` |
| Melee reach & motion | `body_radius / 20.0`, `in_melee_range_est` (`distance <= body_radius + 14.0`), relative approach speed, relative lateral speed |
| Combat state | `hp_pct / 100.0` (+ `hp_known`), `(actor_level - self_level) / 10.0` (+ `level_known`), `con_color` (8-way one-hot), `posture` (5-way one-hot) |
| Aggro / threat | `is_hitting_me`, `hitting_group_member.is_some()`, `victim_group_member_hp_pct / 100.0` (HP% of the groupmate being hit, `0` if none) |

### C. Group Roster Tensor (`group`: `[B, 6, D_grp]` + `group_mask`: `[B, 6]`)
Up to 6 party members (ordered: leader first, then sorted by `spawn_id` / name hash):
- `in_zone`, `is_leader`, `hp_pct / 100` (+ known), `distance / 100`, `sin(rel_bearing)`, `cos(rel_bearing)`, `being_hit_by_any_npc`, `is_goal_assist_member`.

---

## 3. Factored Action Space & Hard Action Masking

The model outputs concurrent sub-actions that map directly into `AgentIntent` (matching `crates/eq-client-agent/src/action.rs`):

| Head | Output Space | Mapping to `AgentIntent` | Hard Action Mask |
| --- | --- | --- | --- |
| **1a. Locomotion Mode** | Categorical (`3`): `Idle`, `Steer`, `NavigateToGoal` | `Idle` -> `LocomotionIntent::Idle`; `Steer` -> uses Head 1b; `NavigateToGoal` -> `NavigateTo` active camp/target/member coord via `rerecast` navmesh | Mask `NavigateToGoal` if `!navmesh_ready` or no spatial goal/target |
| **1b. Continuous Steer** | 3-d Squashed Gaussian (`tanh`) for `(forward, strafe, turn)` in `[-1, 1]^3` | `LocomotionIntent::Steer { forward, strafe, turn }` when Mode == `Steer` | Zero out when `posture == Sitting` or `stunned` |
| **2. Target Pointer** | Pointer logits over `[NoChange, ClearTarget, AssistMember_0..5, Entity_0..23]` | `CombatAction::Target(spawn_id, revision)` / `TargetClear` / `Assist(member_spawn_id)` | Mask padding slots; mask `AssistMember_i` if member not in zone; mask non-targetable corpses when fighting |
| **3. Auto-Attack** | Categorical (`3`): `NoOp`, `AttackOn`, `AttackOff` | `CombatAction::SetAutoAttack(true/false)` | Mask `AttackOn` if no living hostile NPC target or already `auto_attack_on`; mask `AttackOff` if already `!auto_attack_on` |
| **4. Melee Ability** | Categorical (`1 + 9`): `NoOp` or fixed melee skill slot `0..8` | `CombatAction::UseAbility { skill_id }` | Mask any skill where `!has_skill || !ready || stunned || posture != Standing` |
| **5. Posture** | Categorical (`3`): `NoOp`, `Stand`, `Sit` | `CombatAction::SetPosture(Stand/Sit)` | Mask `Stand` if already `Standing`; mask `Sit` if `auto_attack_on`, `stunned`, or any actor has `is_hitting_me` |

> **Why `NavigateToGoal` is included alongside `Steer`:** Delegating macro wall-avoidance and long-distance camp/target runs to `rerecast` navmesh keeps the neural network focused on what ML excels at—melee spacing, facing/rear-arc positioning, chasing fleeing mobs, add awareness, and combat timing—cutting RL sample requirements dramatically.

---

## 4. Model Architecture (~1.5M–3M Parameters)

Use an **Entity-Attention + GRU Actor-Critic** architecture—small enough for **<1 ms batched inference (`B = 128`) on a 32 GB GPU** and **<1 ms single-agent CPU ONNX inference**, yet expressive enough for variable-size crowds and group roles:

```text
self_vec [B, D_self] ──► MLP(256 -> 128) ──► self_emb [B, 128]
entities [B, 24, D_ent] ──► MLP(D_ent -> 128) ──► 2x TransformerEncoderLayer(d=128, heads=4, ff=256)
                                                       │
group    [B, 6, D_grp]  ──► MLP(D_grp -> 128) ─────────┤
                                                       ▼
                         CrossAttention(Q=self_emb, K/V=[entities, group]) ──► ctx [B, 128]
                                                       │
                         concat([self_emb, ctx]) [B, 256]
                                                       ▼
                         GRU(input=256, hidden=256, layers=1)  (state h_t reset on episode_reset)
                                                       │
                    ┌──────────────────────────────────┴───────────────────────────┐
                    ▼                                                              ▼
            Actor Heads (masked)                                            Value Head V(s)
   - LocomotionMode(3) + SteerMean/LogStd(3)                                 MLP(256 -> 1)
   - TargetPointer: dot(proj(h_t), entity_tokens) + [NoChange, Clear, Assist_0..5]
   - AutoAttack(3), Ability(10), Posture(3)
```

### Key Implementation Details
- **Hidden state lifecycle:** Maintain a dictionary `hidden[agent_id]: Tensor[1, 256]` inside the inference/VecEnv server. Zero `hidden[agent_id]` whenever `AgentStepInput.episode_reset == true` (initial spawn, death/respawn, zone change) or when an `agent_id` disconnects.
- **Weight initialization:** Orthogonal init (`gain = sqrt(2)` for hidden layers, `gain = 0.01` for actor logits/means, `gain = 1.0` for value head) for stable PPO fine-tuning after BC.
- **Parameter budget:** ~1.8M parameters (~7 MB FP32, ~3.5 MB BF16).

---

## 5. Three-Stage Training Pipeline

Pure RL from scratch on a real-time EQEmu server is unnecessarily slow. Use a three-stage progression:

### Stage 1 — Offline Behavior Cloning (`train_bc.py`)
Bootstrap a competent melee policy in minutes on the 5090 without waiting on live server ticks:
1. **Datasets (`.eqtraj`):**
   - **Bootstrap heuristic set:** 500k–2M frames recorded from `HeuristicMeleePolicy` running 6–12 concurrent headless characters across diverse zones (flat ground, hills, doors, solo + 3-person group).
   - **Human demonstration set:** 20k–100k frames recorded via `eq-client --record-trajectories` during real solo and group melee play (upweight human frames `3x–5x` in sampling so the policy adopts human-like smoothness and combat habits).
2. **Sequence batching:** Sample truncated BPTT chunks (`seq_len = 32` ticks = 3.2 s, batch size `128–256`) respecting episode boundaries (`episode_reset`).
3. **Loss function:**
   ```text
   L_BC = w_mode * CE(mode)
        + w_steer * Huber(steer_pred, steer_target) * I(mode == Steer)
        + w_ptr * WeightedCE(target_ptr)       # upweight target switches & assists
        + w_atk * WeightedCE(auto_attack)      # upweight AttackOn/AttackOff transitions
        + w_ab  * WeightedCE(ability)          # upweight skill fires over NoOp
        + w_pos * WeightedCE(posture)
   ```
4. **Validation split:** Hold out 10% of complete episodes (never split random frames within an episode) and track per-head accuracy, steer MSE, and rare-event recall (`Taunt`, `Assist`, `Sit`, target switch).

### Stage 2 — DAgger / Human Takeover Corrections
Run the Stage 1 model in graphical `eq-client` or watched headless sessions:
- Whenever the agent gets stuck on geometry, fails to peel an add, or mispositions, take manual control (`TrajectorySource::HumanTakeover`), fix the situation, and hand control back.
- Append those corrective `.eqtraj` segments to the dataset (upweighted `5x`) and re-run Stage 1 fine-tuning (~2–5 minutes on the 5090). This rapidly eliminates compounding distribution-shift errors.

### Stage 3 — Online Vectorized PPO Fine-Tuning (`train_ppo.py`)
Fine-tune the Stage 1/2 checkpoint live against a private EQEmu arena to surpass heuristic performance:
- **Vectorized rollouts:** Run `N = 12–32` concurrent headless melee characters (isolated solo fighters + 3-person melee groups) connected over the single batched loopback IPC (`TickBatch` / `ActionBatch`) at 10 Hz (`120–320` env steps/sec).
- **Update cadence:** Rollout buffer `T = 128` ticks per agent (`1,536–4,096` transitions per PPO update), `4` epochs, mini-batch sequence chunks `seq_len = 32`, GAE (`gamma = 0.99`, `lambda = 0.95`), clip `epsilon = 0.15`, entropy bonus `0.005`.
- **BC-Anchor KL Regularization (critical for player-like behavior):**
  Keep a frozen copy of the Stage 1/2 BC policy `pi_bc` and add a KL penalty `beta_kl * KL(pi_theta || pi_bc)` (starting `beta_kl = 0.05`, annealing gently to `0.01`). This prevents RL from exploiting weird twitchy movement artifacts and preserves natural human-like motion while optimizing combat outcomes.

#### Shaped Reward Specification (Phase 1 Solo & Group Melee)

| Signal | Reward | Purpose |
| --- | --- | --- |
| Damage dealt to valid target | `+1.0 * (dmg / est_target_hp)` (capped per tick) | Primary offensive progress |
| Target killed (`ActorDied { was_target: true }`) | `+2.0` | Crisp kill completion |
| Damage taken | `-0.8 * (dmg / self_max_hp)` | Efficient positioning, mitigation, avoiding unnecessary adds |
| Self died (`SelfDied`) | `-5.0` | Strong survival boundary |
| Action feedback errors (`TooFarAway`, `CannotSeeTarget`, `NotStanding`) | `-0.05` per event | Eliminates wasted swings and facing errors |
| Melee uptime (in combat, valid target, in range & facing) | `+0.02` per tick | Smoothly bridges sparse damage ticks |
| **Role: `MainTank`** aggro control | `+0.03`/tick while engaged NPC `is_hitting_me`; `-0.08`/tick while any hostile NPC has `hitting_group_member.is_some()` | Directly teaches proactive `Taunt` and peel positioning |
| **Role: `MeleeDps`** assist & rear arc | `+0.02`/tick when attacking tank's target from rear arc (`abs(target_facing_rel) > 2.0 rad`); `-0.04`/tick if `is_hitting_me` while tank is alive | Teaches clean `/assist` and back-arc positioning |
| Out-of-combat recovery (`GoalDirective::Rest`) | `+0.02`/tick while sitting and `hp_pct < target_hp_pct` | Teaches sitting to regen between pulls |
| Smoothness regularization | `-0.01 * ||steer_t - steer_{t-1}||^2` | Keeps movement looking like a real player, not 10 Hz jitter |

---

## 6. Local Private EQEmu Eval Arena & KPIs

Never evaluate policies by gut feel alone. Run a fixed 4-scenario local EQEmu benchmark suite after every training milestone and log results to `eval_report.json` + TensorBoard:

| Benchmark | Roster | Duration | What It Tests |
| --- | --- | --- | --- |
| `solo_flat_melee` | 1 melee fighter | 10 min | Basic target acquisition, range, facing, auto-attack, Kick/Bash cadence |
| `solo_fleeing_and_obstacles` | 1 melee fighter | 10 min | Chasing low-HP fleeing mobs around walls/trees/doors via `Steer` + `NavigateToGoal` |
| `solo_adds_and_rest` | 1 melee fighter | 15 min | Switching targets on adds, sitting to regen below HP threshold, death/respawn recovery |
| `group_tank_2dps` | 1 `MainTank` + 2 `MeleeDps` | 15 min | Group formation, `/assist`, `Taunt` on aggro loss, rear-arc DPS positioning |

**Server-side episode hygiene:** Use a private EQEmu server-side Lua/Perl arena controller (never agent-side GM commands) to keep camp mobs populated and reset characters cleanly between benchmark runs.

### Tracked KPIs (Compare Every Checkpoint Against `HeuristicMeleePolicy`)
- **Combat effectiveness:** `kills_per_hour`, `mean_ttk_sec`, `deaths_per_hour`, `dmg_taken_per_kill`.
- **Execution hygiene:** `pct_ticks_too_far_or_cannot_see`, `ability_utilization_pct` (fraction of ready ticks used in combat), `stuck_ticks_pct`.
- **Group play:** `tank_aggro_share_pct` (fraction of combat ticks mobs hit the tank vs. DPS), `dps_assist_latency_ms`, `dps_rear_arc_pct`.
- **Player-likeness & performance:** `steer_jerk_l2` (mean `||steer_t - steer_{t-1}||`), batched GPU inference latency (`p50` / `p99` ms for `B = 64` and `B = 128`).

---

## 7. Artifact Layout, ONNX Export & Phase 2 LLM Hook

### Saved Run Artifacts (Local Only, Gitignored)
```text
tools/agent-trainer/runs/<run_name>/
├── config.json              # hyperparameters, seed, dataset manifest
├── featurizer_config.json   # OBS_SCHEMA_VERSION, skill_id list, norm constants
├── model_best.pt            # PyTorch checkpoint (actor + critic + optimizer)
├── model_best.onnx          # stateless-step ONNX: (self_vec, entities, group, h_in) -> (action_logits, h_out)
├── eval_report.json         # benchmark KPIs vs heuristic baseline
└── tb/                      # TensorBoard event files
```

### Runtime Modes
1. **Batched GPU inference server (`serve.py`):** Loads `model_best.pt` on the 32 GB GPU, serves `ipc://127.0.0.1:PORT` (`TickBatch` -> `ActionBatch`) for 50–128 concurrent headless characters in **<2 ms/tick**.
2. **Embedded CPU ONNX (optional Phase 1.5):** Load `model_best.onnx` directly inside `eq-client-agent` (`ort`) for single-client or zero-Python deployments.

### Forward Path to Phase 2 (Two-Tier Hybrid on the Same 32 GB GPU)
Because the Tier 1 tactical model uses **<20 MB of VRAM**, the same 32 GB GPU comfortably co-hosts a **Tier 2 local LLM (e.g., 1.5B–4B or 7B–8B quantized via vLLM / llama.cpp)** running asynchronously at ~0.2–0.5 Hz (or event-driven on tells, group invites, camp clears, deaths). Tier 2 never controls movement directly—it only issues updated `GoalDirective`s (`HoldCamp`, `EngageTarget`, `AssistMember`, `Rest`, `MoveTo`) and `SocialAction`s (chat, group invites), keeping Tier 1 reactive at 10 Hz.

---

## 8. Implementation Checklist for the Training Agent

Build `tools/agent-trainer/` in this order so each layer is unit-tested before attaching live EQEmu rollouts:

1. **Environment bootstrap:** Set up `tools/agent-trainer/pyproject.toml`, `.gitignore` for `runs/` and `*.eqtraj`, and verify PyTorch 2.7+ / CUDA 12.8+ Blackwell (`sm_120`) GPU tensor execution via a smoke test.
2. **Wire-compatible IPC server (`ipc_server.py`):** Implement the length-prefixed MessagePack loopback server (`TickBatch` / `ActionBatch`) with `TCP_NODELAY`, per-`agent_id` GRU hidden-state tracking, and unit tests using synthetic payloads matching `docs/agent-architecture-spec.md`.
3. **Dataset & Featurizer (`dataset.py`, `featurizer.py`):** Implement the `.eqtraj` reader, exact egocentric/entity-set tensor encoder, rolling `EventRing` aggregator, and hard action masks. Unit-test NaN-freedom, mask validity, and invariance under arbitrary world `(x, y)` translations and rotations.
4. **Model & Latency Benchmark (`model.py`):** Implement the Entity-Attention + GRU Actor-Critic (~1.8M params) and benchmark batched BF16 inference (`B = 64, 128`) on the local GPU to confirm **<2 ms** forward latency.
5. **Stage 1 BC Trainer (`train_bc.py`):** Implement sequence-chunked Behavior Cloning with masked multi-head loss, rare-action class weights, episode-level train/val split, and TensorBoard logging. Validate convergence on synthetic + heuristic `.eqtraj` data.
6. **Stage 3 Vectorized PPO (`train_ppo.py`) & Inference Server (`serve.py`):** Implement live batched rollout collection over the loopback IPC, GAE + clipped PPO with BC-KL regularization, solo/group reward computation, and `eval_arena.py` KPI reporting.
7. **ONNX Export (`export_onnx.py`):** Export single-step `(obs_tensors, h_in) -> (action_outputs, h_out)` to ONNX and verify numerical parity against PyTorch (`max_abs_diff < 1e-4`).
