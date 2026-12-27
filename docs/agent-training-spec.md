# Agent Training Spec (Fast Tactical Model on Local GPU)

[Documentation index](README.md) · [Architecture](../ARCHITECTURE.md) · [Agent architecture spec](agent-architecture-spec.md)

> **Companion Spec:** Pairs with the [Agent architecture spec](agent-architecture-spec.md). The Rust team (`#1718`) owns `crates/eq-client-agent` (authoritative schema + `fixtures/v1/` golden fixtures), shared gameplay mechanics, graphical and headless hosts, `HeuristicMeleePolicy`, causal `.eqtraj` recording, and IPC client. **This spec (`#1719`) defines the Python/PyTorch featurization, training, evaluation, inference serving, and ONNX export stack** owned by the ML/training team.
>
> **Phase 1 Goal:** Train a small, fast, **goal-conditioned melee combat policy** (`pi(AgentIntent | AgentObservation, GoalDirective)`) for both **solo** and **group** melee play (`Solo`, `MainTank`, `MeleeDps`) at **10 Hz**, usable identically in **graphical `eq-client`** (with immediate manual takeover and `HumanTakeover` DAgger capture) and **multi-session `ma-headless`**.
> **Deferred to Phase 2+:** `Puller` role, looting, trading, spellcasting, and fine-tuning the Tier 2 strategic/social LLM planner.

---

## 1. System Boundary, Server Rules & Hardware Targets

### Strict Server, Privacy & Security Rules
- **Private local EQEmu only:** All trajectory recording, offline evaluation, online PPO training, and live serving run **strictly against your own private EQEmu server on a local address** (`127.0.0.1` or private local LAN endpoint)—**never** against Project 1999, TAKP, Quarm, or any public EQEmu server.
- **No player names or chat in training files:** Tier 1 never reads strings. By default, `.eqtraj` recordings strip `ActorObs::name`, `GroupMemberObs::name`, and `AgentEvent::Chat` ([Agent architecture spec](agent-architecture-spec.md) Section 3A). Never commit `.eqtraj` files, checkpoints (`.pt`, `.onnx`), logs, credentials, or local server configs.
- **Safe checkpoint loading:** Always load PyTorch checkpoints with `torch.load(..., weights_only=True)` and store hyperparameters/featurizer metadata in separate JSON files.

### Where Training Code Lives & Cross-Team Fixture Contract
- **Directory:** `tools/agent-trainer/` (standalone Python package with `pyproject.toml`, a pinned lock file such as `uv.lock` / `requirements.lock`, `pytest`, and `.gitignore` rules excluding `runs/`, `*.eqtraj`, `*.pt`, and `*.onnx`).
- **Shared golden fixture tests:** `tools/agent-trainer/tests/test_schema_fixtures.py` deserializes and round-trips every `.msgpack` fixture in `crates/eq-client-agent/fixtures/v1/` (owned by `#1718`), verifying `PROTOCOL_VERSION = 1`, `OBS_SCHEMA_VERSION = 1`, named-map encoding, externally tagged enums, explicit `nil` optionals, and `AgentObservation` / `AgentIntent` / `TickBatch` / `ActionBatch` / `TrajectoryFrame` parity before either full implementation is finished.

### Target GPU Environment & Performance Reporting Rules
- **Workstation target:** Windows 11 or Linux with a **32 GB Blackwell GPU (e.g., RTX 5090 / `sm_120`)** running alongside the local EverQuest installation, private EQEmu server, graphical `eq-client`, and multi-session `ma-headless`.
- **Python & PyTorch:** Python 3.12 with **a current stable PyTorch built for CUDA 13 (e.g., PyTorch 2.16+)** pinned in the lock file.
- **Core dependencies:** `torch`, `msgpack`, `numpy`, `zstandard`, `onnx`, `onnxruntime` (or `onnxruntime-gpu`), `tensorboard`, `pytest`.
- **Precision:** `bfloat16` autocast for training and batched GPU serving; `float32` ONNX export for portable deployment.
- **Latency targets (treated as targets until measured on the workstation):**
  - **Target:** `<2 ms` GPU forward pass (`p99`) at batch sizes `B = 64` and `B = 128` in BF16; `<1 ms` single-agent CPU ONNX target.
  - **Mandatory reporting format:** Every benchmark report must state exact CPU/GPU hardware, PyTorch/CUDA version, batch sizes (`B = 1, 6, 32, 64, 128`), and `p50` / `p95` / `p99` latency split into **four separate components**:
    1. Serialization / deserialization (Rust + Python MessagePack)
    2. Loopback TCP transport (`127.0.0.1`)
    3. Python featurization + GPU model forward pass
    4. End-to-end decision latency (`obs` snapshot -> `ActionBatch` applied in runner)

---

## 2. Exact Observation Featurization (`AgentObservation` -> Tensors)

**Strict Generalization & Invariance Rule:** **Zero raw strings** (zone names, actor names, chat), **zero raw world `(x, y)` coordinates**, and **zero absolute compass heading (`sin(heading)` / `cos(heading)`)** enter the Tier 1 neural network. Every spatial feature is strictly **egocentric (player-relative)** and **scale-normalized**, so the featurizer passes exact translation + yaw-rotation invariance tests and generalizes across all EQ zones.

### A. Self + Goal Vector (`self_vec`: `[B, D_self]`)
Continuous values clipped to `[-5.0, 5.0]` after normalization; missing `Option<T>` values encoded as `0.0` paired with an explicit `*_known` binary flag (`0.0` / `1.0`):

| Group | Features | Encoding |
| --- | --- | --- |
| Vitals & status | `hp_pct / 100`, `endurance_pct / 100` (+ `endurance_known`), `auto_attack_on`, `stunned`, `unconscious`, `stuck` | Continuous + binary flags |
| Self motion (egocentric) | Local forward speed, local right speed, vertical speed (`vel` rotated into self heading frame, `/ 50.0`) — **no absolute heading** | 3 continuous floats |
| Identity & posture | `posture` (5-way one-hot), `class_id` (16-way one-hot) | Categorical |
| Active `GoalDirective` | Directive kind (7-way one-hot), `CombatRole` (3-way one-hot: `Solo`, `MainTank`, `MeleeDps`), goal-relative distance (`/ 100`), `sin(goal_bearing)`, `cos(goal_bearing)`, `goal_delta_z / 20`, `goal_radius / 50`, `rest_target_hp / 100` | Categorical + egocentric continuous |
| Melee abilities (from `eq_network_game::abilities::Ability`) | Fixed 12-slot table: `Kick`, `Bash` (incl. large-race Slam), `Backstab`, `Frenzy`, `FlyingKick`, `RoundKick`, `TigerClaw`, `EagleStrike`, `DragonPunch`, `Taunt`, `Mend`, `BindWound`. Per slot: `[has_skill, ready, clamp(remaining_ms / 10000, 0, 1)]` | Fixed-slot vector (`12 * 3 = 36` floats) |
| Local nav hints | `navmesh_ready`, `target_reachable` (+ known), `target_los` (+ known), `clearance_rays[8] / 50.0` | Flags + 8 normalized rays |
| Rolling `EventRing` + outcome summary | 1.0 s and 5.0 s decaying counters: `dmg_dealt`, `dmg_taken`, `too_far_err`, `cannot_see_err`, `not_standing_err`, `ability_not_ready_err`, `target_pending_rejects`, `killed_target_recent` | Log-scaled (`log1p(x)`) |

### B. Entity Set Tensor (`entities`: `[B, 24, D_ent]` + `entity_mask`: `[B, 24]`)
Up to `MAX_NEARBY_ACTORS = 24` slots sorted by 3D distance (always ensure the current `target`, if any, is included and marked `is_current_target = 1.0`):

| Feature | Encoding |
| --- | --- |
| Identity & eligibility | `kind` (4-way one-hot), `hostility` (4-way one-hot: `Unknown`, `Friendly`, `Neutral`, `Hostile`), `attackable` (canonical verdict from Rust), `is_current_target`, `is_group_member`, `is_goal_subject` |
| Egocentric geometry | `distance / 100.0`, `log1p(distance) / 5.0`, `delta_z / 20.0`, `sin(rel_bearing)`, `cos(rel_bearing)`, `sin(target_facing_rel)`, `cos(target_facing_rel)` |
| Melee reach & motion | `body_radius / 20.0`, `in_melee_range` (from Rust `eq_network_game::abilities::in_melee_range`), `melee_reach / 30.0`, relative approach speed, relative lateral speed |
| Combat state | `hp_pct / 100.0` (+ `hp_known`), `(actor_level - self_level) / 10.0` (+ `level_known`), `con_known` flag + `con_color` (8-way one-hot, zeroed when `!con_known`), `posture` (5-way one-hot) |
| Aggro / threat | `is_hitting_me`, `hitting_group_member.is_some()`, `victim_group_member_hp_pct / 100.0` (`0` if none) |

### C. Group Roster Tensor (`group`: `[B, 6, D_grp]` + `group_mask`: `[B, 6]`)
Up to 6 party members in **deterministic order**: leader first, then in-zone members by `spawn_id` ascending, then out-of-zone members by `roster_index` ascending (**never** Python's salted string `hash()`):
- `in_zone`, `is_leader`, `hp_pct / 100` (+ known), `distance / 100`, `sin(rel_bearing)`, `cos(rel_bearing)`, `being_hit_by_any_npc`, `is_goal_assist_member`.

---

## 3. Factored Action Heads & Hard Action Masking

Every model head maps **1:1** to the structured `AgentIntent` (`locomotion` + `CombatIntent`) in [Agent architecture spec](agent-architecture-spec.md) Section 6D. Rust still validates every action at dispatch even with Python masking.

| Head | Output Space | Mapping to `AgentIntent` | Hard Action Mask |
| --- | --- | --- | --- |
| **1a. Locomotion Mode** | Categorical (`4`): `Idle`, `Steer`, `StickTarget`, `NavigateToGoal` | `Idle` -> `Idle`; `Steer` -> Head 1b; `StickTarget` -> `StickTarget { spawn_id, revision, desired_range: melee_reach * 0.8, behind: role == MeleeDps }` on current target; `NavigateToGoal` -> `NavigateTo` active camp/target/member coord. (`FaceHeading` is runtime/heuristic-only and maps to `Steer` via `applied_steer`.) | Mask `StickTarget` if no valid living target; mask `NavigateToGoal` if `!navmesh_ready` or no spatial goal/target |
| **1b. Continuous Steer** | 3-d Squashed Gaussian (`tanh`) for `(forward, strafe, turn)` in `[-1, 1]^3` | `LocomotionIntent::Steer { forward, strafe, turn }` when Mode == `Steer` | Zero out when `posture == Sitting` or `stunned` |
| **2. Target Pointer** | Pointer logits over `[NoChange, ClearTarget, AssistMember_0..5, Entity_0..23]` | `combat.target = Some(Select / Clear / Assist)` (or `None` for `NoChange`). Note: `Consider` is run automatically by the Rust host on unconsidered camp NPCs in Phase 1. | Mask padding slots; mask `AssistMember_i` if member not in zone or missing revision; mask non-`attackable` entities on combat goals (entities with `Hostility::Unknown` remain masked for attack until considered/hostile unless explicitly authorized by `GoalDirective`) |
| **3. Auto-Attack** | Categorical (`3`): `NoOp`, `AttackOn`, `AttackOff` | `combat.auto_attack = None / Some(true) / Some(false)` | Mask `AttackOn` if target changed this tick (target-mutation barrier), or no current target with `attackable == true`, or already `auto_attack_on`, or `posture != Standing`; mask `AttackOff` if already `!auto_attack_on` |
| **4. Melee Ability** | Categorical (`1 + 12`): `NoOp` or canonical `Ability` slot `0..11` | `combat.ability = None / Some(ability)` | Mask all abilities if target changed this tick; mask any slot where `!has_skill || !ready || stunned || posture != Standing` (Rust `ready` already enforces shared `Recovery::Strike` recovery and prerequisites) |
| **5. Posture** | Categorical (`3`): `NoOp`, `Stand`, `Sit` | `combat.posture = None / Some(Stand) / Some(Sit)` | Mask `Stand` if already `Standing`; mask `Sit` if `auto_attack_on`, `stunned`, or any actor has `is_hitting_me` |

> **Target-mutation barrier coupling in Python:** Sample/decode Head 2 (`Target Pointer`) before evaluating Heads 3–4 (`Auto-Attack`, `Melee Ability`). Whenever Head 2 selects `ClearTarget`, `AssistMember_i`, or a new `Entity_j != current_target`, automatically mask Heads 3–4 to `NoOp` for that tick—matching Rust's target-mutation barrier ([Agent architecture spec](agent-architecture-spec.md) Section 5A) so Python never emits doomed same-tick `Assist + AttackOn + Kick` combinations.

---

## 4. Model Architecture (~0.9M Parameters)

Use an **Entity-Attention + GRU Actor-Critic**:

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
                         GRU(input=256, hidden=256, layers=1)  (state h_t reset on recurrent_reset)
                                                       │
                    ┌──────────────────────────────────┴───────────────────────────┐
                    ▼                                                              ▼
            Actor Heads (masked)                                            Value Head V(s)
   - LocomotionMode(4) + SteerMean/LogStd(3)                                 MLP(256 -> 128 -> 1)
   - TargetPointer: dot(proj(h_t), entity_tokens) + [NoChange, Clear, Assist_0..5]
   - AutoAttack(3), Ability(13), Posture(3)
```

### Parameter & Memory Budget
- Encoders + 2x Transformer layers (`d=128, ff=256`) + Cross-Attention: `~0.39M`
- 1-layer GRU (`256 -> 256`): `~0.39M`
- Actor heads + Value head: `~0.10M`
- **Total:** **~0.9M parameters** (~3.6 MB FP32, ~1.8 MB BF16).

### Recurrent Hidden-State Lifecycle (Aligned With Architecture Spec Section 8)
- **Live inference (`serve.py`):** Maintain `hidden[agent_id]: Tensor[1, 256]`. Zero `hidden[agent_id]` whenever `AgentStepInput.recurrent_reset == true` (which covers `episode_reset` — spawn, death->respawn, zone change, disconnect/reconnect — **and** explicit graphical handback) or when an agent disconnects.
- **Training chunking (avoiding short-window memory truncation):**
  - **PPO:** Store the actual initial hidden state `h_start` at the beginning of each chunk (`seq_len = 64–128` ticks = 6.4–12.8 s) and zero `h` internally on any `recurrent_reset` tick inside the chunk.
  - **BC / DAgger:** Sample contiguous `burn_in + train_len` windows (`32` burn-in ticks + `64` supervised ticks = 9.6 s) within a single `episode_id`, resetting `h` on `recurrent_reset`: run the burn-in prefix with `no_grad()` to warm `h_t`, then compute loss only on the supervised suffix.
- **Initialization:** Orthogonal init (`gain = sqrt(2)` hidden, `gain = 0.01` actor logits/means, `gain = 1.0` value head).

---

## 5. Three-Stage Training Pipeline (All Phase 1 Supported)

### Stage 1 — Offline Behavior Cloning (`train_bc.py`)
1. **Datasets (`.eqtraj`):**
   - **Bootstrap heuristic set:** 500k–2M frames from `HeuristicMeleePolicy` running 6–12 concurrent headless characters across diverse local EQEmu zones (solo + 3-person group).
   - **Human demonstration set:** 20k–100k frames recorded via graphical `eq-client --record-trajectories` (local EQEmu only) during manual solo and group melee play (upweight human frames `3x–5x`).
2. **Causal pairing, label derivation & mask hygiene:**
   - Every frame causally pairs `obs_t` with `intent` + `applied_steer` executed in `[t, t+1)` ([Agent architecture spec](agent-architecture-spec.md) Section 8). Drop frames where `fallback_tick == true`.
   - `intent.combat` is already single-choice-per-head (`CombatIntent`), with multi-press human bursts preserved in `extra_human_actions` for audit/diagnostics.
   - `FaceHeading` frames from heuristics are mapped to `LocomotionMode::Steer` supervised by `applied_steer`. Pure 3-mode `(Idle, Steer, NavigateToGoal)` ablations can likewise supervise continuous `Steer` on every moving frame via `applied_steer`.
   - **Mask-forbidden human actions:** Whenever a recorded human label falls on a masked-out action (e.g., mashing `Kick` during `Recovery::Strike`, or hitting `Sit` while being hit), **zero that head's loss on that frame** (preventing `-inf` / `NaN`) and **increment `masked_human_action_count[head]`** in logs for mask auditing.
3. **Loss function:**
   ```text
   L_BC = w_mode  * CE(mode)
        + w_steer * Huber(steer_pred, applied_steer) * I(mode == Steer)
        + w_ptr   * MaskedWeightedCE(target_ptr)   # upweight target switches & assists
        + w_atk   * MaskedWeightedCE(auto_attack)  # upweight AttackOn/AttackOff transitions
        + w_ab    * MaskedWeightedCE(ability)      # upweight skill fires over NoOp
        + w_pos   * MaskedWeightedCE(posture)
   ```
4. **Validation split:** Split by **complete `episode_id`** (90/10, never random frames); log per-head accuracy, steer MSE, `masked_human_action_count`, and rare-event recall (`Taunt`, `Assist`, `Sit`, target switches).

### Stage 2 — DAgger Human-Takeover Corrections (Phase 1 Enabled!)
Because graphical `eq-client` supports `--policy ipc://127.0.0.1:PORT`, immediate manual takeover, and explicit handback in Phase 1:
- Watch the Stage 1 model play solo or alongside 2 headless party members in graphical `eq-client`.
- Whenever the agent mispositions, misses an add peel, or gets stuck, take over immediately (recording switches seamlessly to `TrajectorySource::HumanTakeover` within the same `episode_id`), fix the situation, and explicitly hand control back.
- Append `HumanTakeover` `.eqtraj` segments (upweighted `5x`) to the BC dataset and fine-tune (~2–5 minutes on GPU) to rapidly eliminate distribution-shift mistakes.

### Stage 3 — Online Asynchronous Vectorized PPO (`train_ppo.py`)
Fine-tune the Stage 1/2 checkpoint live against a private local EQEmu arena without stalling real-time gameplay:

- **Decoupled Two-Process Actor / Learner (Zero Real-Time Stalls):**
  - **Actor process (`serve.py`):** Holds frozen weights `policy_vN`, answers every 10 Hz `TickBatch` within the 80 ms deadline (target `<2 ms` GPU forward pass), and pushes `(obs, intent, log_prob, value, reward, episode_id, episode_reset, recurrent_reset, prev_tick_fallback, h_start)` to a local queue / shared-memory ring buffer. Never runs backward passes.
  - **Learner process (`train_ppo.py`):** Consumes completed rollouts asynchronously, runs `4` PPO epochs on GPU, writes `policy_v(N+1)` atomically, and signals the Actor to swap weights cleanly **between episodes** (or atomically between ticks).
  - **Fallback exclusion:** Any transition with `prev_tick_fallback == true` is **masked out of policy/value loss** and breaks GAE accumulation so missed-deadline ticks never corrupt training.
- **Long-Horizon Hyperparameters:**
  - `gamma = 0.998` at 10 Hz -> effective horizon `500` ticks (**50 seconds**; a death 30 s away weighs `55%`, 60 s away weighs `30%`).
  - `gae_lambda = 0.97`, rollout length **`T = 512` ticks per agent (51.2 seconds)**, chunk `seq_len = 64–128` with saved `h_start`, clip `epsilon = 0.15`, entropy bonus `0.005`.
  - **BC-Anchor KL Regularization:** Keep a frozen `pi_bc` anchor and add `beta_kl * KL(pi_theta || pi_bc)` (`0.05` annealing to `0.01`) to preserve human-like smoothness while optimizing combat outcomes.
- **Real-Time Wall-Clock Budget:**
  - `N = 12–32` concurrent headless characters at 10 Hz produce **`120–320` env steps/sec**.
  - **1M steps = ~0.9 to 2.3 hours**; **10M steps = ~9 to 23 hours** on local EQEmu. Plan Stage 3 as targeted **1M–5M step fine-tuning** on top of Stage 1/2 BC+DAgger.

#### Shaped Reward Specification (Progress-Based, Zero Stalling Incentives)
**Rule:** Pay **strictly for progress, kill completion, and goal obedience**, paired with a **small per-tick combat time cost** and **penalties for errors/aggro loss**. Never pay positive per-tick bonuses simply for remaining in a fight. Match delayed outcomes (`action_outcomes`, `CombatHit`, `ActionFeedback`) using `origin_tick_id` where applicable so error penalties attribute accurately.

| Signal | Reward | Purpose |
| --- | --- | --- |
| Damage dealt to goal-authorized target | `+1.0 * (dmg / est_target_max_hp)` | Primary offensive progress (`+1.0` total per kill) |
| **`MeleeDps` rear-arc damage modifier** | `+0.25 * (dmg / est_target_max_hp)` extra *only on actual damage dealt* when `abs(target_facing_rel) > 2.0 rad` | Rewards back-arc positioning strictly proportional to progress, zero stalling value |
| Kill bonus (`ActorDied { was_target: true }` on goal-authorized target) | `+2.0` | Crisp kill completion |
| Damage taken | `-0.8 * (dmg / self_max_hp)` | Mitigation, positioning, avoiding unnecessary adds |
| Self died (`SelfDied`) | `-6.0` | Strong survival boundary |
| Per-tick combat time cost | `-0.004` per tick while engaged in combat (`-0.04 / sec`) | Ensures fast kills strictly beat slow fights |
| Action feedback / local rejection errors (`TooFarAway`, `CannotSeeTarget`, `NotStanding`, `TargetPendingConfirmation`) | `-0.04` per event | Eliminates wasted swings, facing errors, and barrier conflicts |
| **`MainTank` aggro loss penalty** | `-0.05` per tick whenever any active engaged hostile NPC has `hitting_group_member.is_some()` | Penalty-only (unfarmable); immediately motivates `Taunt` and peeling |
| **`MeleeDps` aggro penalty** | `-0.04` per tick when `is_hitting_me` while tank is alive and in zone | Discourages pulling/holding aggro off the tank |
| **Goal: `MoveTo` / `HoldCamp` / `FollowMember`** | Potential-based shaping `gamma * Phi(s') - Phi(s)` with `Phi(s) = -0.02 * clamp(dist_to_goal, 0, 100)`; `-0.01`/tick outside `HoldCamp.radius` (while not chasing a fleeing engaged mob) or `FollowMember.distance + 10`; `+0.5` one-time arrival completion for `MoveTo` | Bounded telescoping progress; enforces camp/follow/travel obedience without farming |
| **Goal: `EngageTarget` / `AssistMember`** | Damage/kill rewards apply **only** to the designated target (or assisted member's hostile target); unauthorized targets earn `0` offensive reward | Enforces strict target obedience |
| **Goal: `Rest { target_hp_pct }`** | `+1.0 * max(0, hp_pct' - hp_pct) / 100` while `posture == Sitting` and below `target_hp_pct`, plus `-0.002`/tick while still below `target_hp_pct` | Progress-based regen; sitting recovers ~3x faster so it strictly beats standing |
| **Goal: `Idle`** | `-0.005` per tick if moving unnecessarily | Keeps idle agents calm |
| Smoothness regularization | `-0.005 * ||steer_t - steer_{t-1}||^2` | Keeps movement smooth and player-like |

#### On-Paper Sanity Check (`gamma = 0.998` at 10 Hz, Best-Case 0 Damage Taken)
Even with zero damage taken (which only penalizes slow fights further), every role strictly prefers fast, clean kills:

| Scenario (`gamma = 0.998`) | Discounted Damage | Discounted Kill (`+2.0`) | Combat Time Cost (`-0.004/tick`) | Total Return |
| --- | --- | --- | --- | --- |
| **Solo / MainTank** — Fast kill (15 s = 150 ticks, aggro held) | `+0.86` | `+1.48` | `-0.52` | **`+1.82`** |
| **Solo / MainTank** — Slow kill (60 s = 600 ticks, aggro held) | `+0.55` | `+0.60` | `-1.40` | **`-0.25`** |
| **Solo / MainTank** — Infinite stalling (never kills) | `0.00` | `0.00` | `-2.00` | **`-2.00`** |
| **MeleeDps (rear arc)** — Fast kill (15 s, tank holds aggro) | `+1.08` | `+1.48` | `-0.52` | **`+2.04`** |
| **MeleeDps (rear arc)** — Slow kill (60 s, tank holds aggro) | `+0.69` | `+0.60` | `-1.40` | **`-0.11`** |
| **MainTank losing aggro for 5 s** (50 ticks on DPS) | — | — | Extra `-2.50` penalty | Immediately dominates any hesitation to `Taunt` |

---

## 6. Local Private EQEmu Eval Arena & Multi-Run Protocol

Single 10-minute runs (~10–20 kills) are too noisy to compare checkpoints reliably. Standardize `eval_arena.py` as follows:

- **Fixed controlled fixtures:** Fix exact character level, class, equipment, zone, and camp spawns for each scenario. Use a private EQEmu server-side Lua/Perl controller (never agent GM commands) to reset health, positions, and spawns between runs.
- **Multi-run statistical rigor:** Run **at least 5 independent trials** (distinct seeds / spawn timings) for **both** the candidate checkpoint and `HeuristicMeleePolicy`. Report **mean ± std** (and median / IQR). Declare a checkpoint better **only when the gain clearly exceeds run-to-run spread** (e.g., non-overlapping 95% bootstrap confidence intervals across the >=5 runs).

| Benchmark | Roster & Setup | Duration x Runs | What It Tests |
| --- | --- | --- | --- |
| `solo_flat_melee` | 1 melee fighter (fixed level/gear) | 10 min x >=5 | Target acquisition, `in_melee_range`, facing, auto-attack, `Recovery::Strike` cadence |
| `solo_fleeing_and_obstacles` | 1 melee fighter | 10 min x >=5 | Chasing fleeing mobs around walls/trees/doors via `Steer` / `StickTarget` / `NavigateToGoal` |
| `solo_adds_and_rest` | 1 melee fighter | 15 min x >=5 | Switching targets on adds, `GoalDirective::Rest` sitting recovery, death/respawn recovery |
| `group_tank_2dps` | 1 `MainTank` + 2 `MeleeDps` (**group pre-formed by the runner harness** before clock start; supports 1 graphical + 2 headless or 3 headless) | 15 min x >=5 | `/assist`, `Taunt` on aggro loss, rear-arc DPS positioning, `HoldCamp` discipline |

### Tracked KPIs (Logged to `eval_report.json` + TensorBoard)
- **Combat effectiveness:** `kills_per_hour`, `mean_ttk_sec`, `deaths_per_hour`, `dmg_taken_per_kill`.
- **Goal obedience:** `goal_compliance_pct` (% of ticks satisfying the active `GoalDirective`).
- **Execution hygiene:** `pct_ticks_too_far_or_cannot_see`, `ability_utilization_pct`, `stuck_ticks_pct`, `fallback_ticks_pct`, `rejected_actions_pct`.
- **Group play:** `tank_aggro_share_pct`, `dps_assist_latency_ms`, `dps_rear_arc_pct`.
- **Player-likeness & measured latency:** `steer_jerk_l2` (mean `||steer_t - steer_{t-1}||`), plus `p50`/`p95`/`p99` measurements split into serialization, loopback, featurization+inference, and end-to-end latency for `B = 1, 6, 32, 64, 128` alongside hardware/CUDA versions.

---

## 7. Artifact Layout, ONNX Export & Phase 2 LLM Path

### Saved Run Artifacts (Local Only, Gitignored)
```text
tools/agent-trainer/runs/<run_name>/
├── config.json              # hyperparameters, seed, dataset manifest
├── featurizer_config.json   # OBS_SCHEMA_VERSION, canonical Ability slot order, norm constants
├── model_best.pt            # PyTorch state_dict only (loaded via weights_only=True)
├── model_best.onnx          # stateless-step ONNX: (self_vec, entities, group, h_in) -> (action_outputs, h_out)
├── eval_report.json         # >=5-run benchmark KPIs (mean ± std) + measured latency breakdown
└── tb/                      # TensorBoard event files
```

### Runtime Modes & Phase 2 Path
1. **Batched GPU inference server (`serve.py`):** Loads `model_best.pt` (`weights_only=True`), serves `ipc://127.0.0.1:PORT` (`TickBatch` -> `ActionBatch`) for both graphical `eq-client` and multi-session `ma-headless` simultaneously.
2. **Embedded CPU ONNX (optional):** Load `model_best.onnx` directly inside `eq-client-agent` (`ort`) for zero-Python single-client deployments.
3. **Phase 2 Co-Hosted Tier 2 LLM:** Because Tier 1 uses ~0.9M params (<10 MB VRAM including activations), the same 32 GB GPU easily co-hosts a Tier 2 local LLM (1.5B–8B quantized) running asynchronously at ~0.2–0.5 Hz (or event-driven) to issue `GoalDirective`s and `SocialAction`s while Tier 1 stays reactive at 10 Hz.

---

## 8. Implementation Checklist for the Training Team (`#1719`)

Build `tools/agent-trainer/` in this order so work proceeds in parallel with `#1718` via shared golden fixtures:

1. **Environment & lock file:** Create `tools/agent-trainer/pyproject.toml`, a pinned lock file for Python 3.12 + **current stable PyTorch with CUDA 13 (e.g., 2.16+)**, `.gitignore` for `runs/`, `*.eqtraj`, `*.pt`, `*.onnx`, and a GPU smoke test verifying Blackwell (`sm_120`) BF16 execution.
2. **Shared golden fixture tests (`tests/test_schema_fixtures.py`):** Deserialize and round-trip all `crates/eq-client-agent/fixtures/v1/*.msgpack` files (verifying `PROTOCOL_VERSION`, `OBS_SCHEMA_VERSION`, `CombatIntent`, `ActionOutcome`, `episode_id`, `episode_reset`, `recurrent_reset`, `fallback_tick`, `applied_steer`).
3. **Async IPC server (`serve.py` / `ipc_server.py`):** Implement the length-prefixed named-map MessagePack loopback server with `TCP_NODELAY`, per-`agent_id` GRU hidden-state tracking (`recurrent_reset` clearing), `(session_id, control_epoch, tick_id)` echoing, atomic weight hot-swap between episodes, and fault-injection test mode (configurable artificial delay, dropped/stale/duplicate replies).
4. **Dataset & Featurizer (`dataset.py`, `featurizer.py`):** Implement `.eqtraj` loading, egocentric/entity-set tensorization (12-slot `Ability`, `in_melee_range`, `Hostility`, `con_known`, `attackable`, deterministic group order by `spawn_id`, **no absolute heading**), rolling `EventRing` + outcome aggregator, and hard action masks (including target-mutation barrier coupling). Unit-test NaN-freedom, mask validity, and exact translation + yaw-rotation invariance.
5. **Model & Latency Benchmark (`model.py`):** Implement the ~0.9M-param Entity-Attention + GRU Actor-Critic with 4 locomotion modes (`Idle`, `Steer`, `StickTarget`, `NavigateToGoal`) and measure `p50`/`p95`/`p99` latency for `B = 1, 6, 32, 64, 128` (reporting serialization, loopback, inference, and end-to-end separately).
6. **Stage 1 BC & Stage 2 DAgger (`train_bc.py`):** Implement `32 + 64` burn-in/supervised chunking within `episode_id`, masked multi-head loss with per-head masked-human-action dropping & `masked_human_action_count` logging, `HumanTakeover` upweighting, episode-level 90/10 split, `weights_only=True` checkpoints, and TensorBoard logging.
7. **Stage 3 Async Vectorized PPO (`train_ppo.py`) & Arena Eval (`eval_arena.py`):** Implement decoupled Actor/Learner processes, `gamma = 0.998`, `T = 512`, `prev_tick_fallback` exclusion, BC-KL regularization, progress-only solo/group rewards (with unit tests proving fast-kill > slow-kill for every role), and >=5-run `eval_arena.py` KPI reporting.
8. **ONNX Export (`export_onnx.py`):** Export single-step `(obs_tensors, h_in) -> (action_outputs, h_out)` to ONNX and verify numerical parity against PyTorch (`max_abs_diff < 1e-4`).
