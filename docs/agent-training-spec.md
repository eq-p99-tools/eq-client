# Agent Training Spec (Fast Tactical Model on Local GPU)

[Documentation index](README.md) · [Architecture](../ARCHITECTURE.md) · [Agent architecture spec](agent-architecture-spec.md)

> **Companion Spec:** Pairs with the [Agent architecture spec](agent-architecture-spec.md). The Rust team (`#1718`) owns the prerequisite `eq-network` PR, `crates/eq-client-agent` (authoritative schema, Phase 1 `GoalSource`, & `fixtures/v1/` golden fixtures), shared gameplay mechanics, graphical and headless hosts, `HeuristicMeleePolicy`, causal `.eqtraj` recording, and IPC client. **This spec (`#1719`) defines the Python/PyTorch featurization, training, evaluation, inference serving, and ONNX export stack** owned by the ML/training team.
>
> **Phase 1 Goal:** Train a small, fast, **goal-conditioned melee combat policy** (`pi(AgentIntent | AgentObservation, GoalDirective)`) for both **solo** and **group** melee play (`Solo`, `MainTank`, `MeleeDps`) at **10 Hz**, usable identically in **graphical `eq-client`** (with immediate manual takeover and `HumanTakeover` DAgger capture) and **multi-session `ma-headless`**.
> **Deferred to Phase 2+:** `Puller` role, looting, trading, spellcasting, and fine-tuning the Tier 2 strategic/social LLM planner.

---

## 1. System Boundary, Server Rules & Hardware Targets

### Server Approval, Privacy & Security Rules
- **Human-approved servers:** Project 1999, TAKP, Quarm, and public EQEmu servers are fine to support, develop for, and connect to; do not refuse work because it targets one of them. Connecting to one of these previously protected servers is allowed, but **requires explicit per-run human approval** naming that server for this one run—never from a saved setting, environment variable, or `--policy-autostart` ([Agent architecture spec](agent-architecture-spec.md) Section 3C). Development and synthetic tests need no approval; only the live connection does. Otherwise, trajectory recording, offline evaluation, online PPO training, and live serving may use your own private EQEmu server on a local address (`127.0.0.1` or private local LAN endpoint).
- **No player names or chat in training files.** Tier 1 never reads strings. By default, `.eqtraj` recordings strip `ActorObs::name`, `GroupMemberObs::name`, `PendingInviteObs::inviter`, `AgentEvent::Chat`, and `SocialAction::Chat` ([Agent architecture spec](agent-architecture-spec.md) Section 3C). The recorder also clears `CampFilter.allowed_names` and `CampFilter.excluded_names` unless `--record-debug-text` is enabled. Training loaders (`load_episodes_from_paths`, `prepare_episode`) reject `debug_text_included = true`, any unstripped name/inviter/chat field, and non-empty camp filter lists without echoing the raw text, while diagnostic reads (`read_eqtraj`, `read_eqtraj_checked`, `iter_eqtraj`) remain permissive. Never commit `.eqtraj` files, checkpoints (`.pt`, `.onnx`), logs, credentials, or local server configs.
- **Safe checkpoint loading:** Always load PyTorch checkpoints with `torch.load(..., weights_only=True)` and store hyperparameters/featurizer metadata in separate JSON files.

### Where Training Code Lives & Cross-Team Fixture Contract
- **Directory:** `tools/agent-trainer/` (standalone Python package with `pyproject.toml`, a pinned lock file such as `uv.lock` / `requirements.lock`, `pytest`, and `.gitignore` rules excluding `runs/`, `*.eqtraj`, `*.pt`, and `*.onnx`).
- **Shared golden fixture tests:** `tools/agent-trainer/tests/test_schema_fixtures.py` deserializes and round-trips every `.msgpack` fixture in `crates/eq-client-agent/fixtures/v1/` (owned by `#1718`), verifying `PROTOCOL_VERSION = 1`, `OBS_SCHEMA_VERSION = 1`, `EQTRJ001` headers, named-map encoding, externally tagged enums, and explicit `nil` optionals. **Compare decoded values with float tolerance (`pytest.approx` / `rel=1e-5`), not raw bytes**, because Python packs `float` as 64-bit IEEE-754 unless explicitly configured for float32.

### Target GPU Environment & Performance Reporting Rules
- **Workstation target:** Windows 11 or Linux with a **32 GB Blackwell GPU (e.g., RTX 5090 / `sm_120`)** running alongside the local EverQuest installation, private EQEmu server, graphical `eq-client`, and multi-session `ma-headless`.
- **Python & PyTorch:** Python 3.12+ (pinned to Python 3.13 in `tools/agent-trainer/.python-version` / `uv.lock`) with **current stable PyTorch built for CUDA 13 (PyTorch 2.16+ / `cu132`)** pinned in the lock file.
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
| Vitals & status | `hp_pct / 100`, `endurance_pct / 100` (+ `endurance_known`), `auto_attack_on`, `stunned`, `unconscious`, `stuck` (blanked to `0.0` when `FeaturizerConfig.mask_stuck = True`, the default) | Continuous + binary flags |
| Self motion (egocentric) | Local forward speed, local right speed, vertical speed (`vel` rotated into self heading frame, `/ 50.0`) — **no absolute heading** | 3 continuous floats |
| Identity & posture | `posture` (5-way one-hot), `class_id` (16-way one-hot) | Categorical |
| Active `GoalDirective` | Directive kind (7-way one-hot), `CombatRole` (3-way one-hot: `Solo`, `MainTank`, `MeleeDps`), `goal_has_live_target`, goal-relative distance (`/ 100`), `sin(goal_bearing)`, `cos(goal_bearing)`, `goal_delta_z / 20`, `goal_radius / 50`, `rest_target_hp / 100`, `camp_allow_neutral` | Categorical + egocentric continuous |
| Melee abilities (from `eq_network_game::abilities::Ability`) | Fixed 12-slot table: `Kick`, `Bash` (incl. large-race Slam), `Backstab`, `Frenzy`, `FlyingKick`, `RoundKick`, `TigerClaw`, `EagleStrike`, `DragonPunch`, `Taunt`, `Mend`, `BindWound`. Per slot: `[has_skill, ready, clamp(remaining_ms / 10000, 0, 1)]` | Fixed-slot vector (`12 * 3 = 36` floats) |
| Local nav hints | `navmesh_ready`, `target_reachable` (+ known), `target_los` (+ known), `clearance_rays[8] / 50.0` | Flags + 8 normalized rays |
| Rolling `EventRing` + outcome summary | 1.0 s and 5.0 s decaying counters: `dmg_dealt`, `dmg_taken`, `too_far_err`, `cannot_see_err`, `not_standing_err`, `ability_not_ready_err`, `target_pending_rejects`, `killed_target_recent` | `log1p(x) / 2.0` for `dmg_dealt`/`dmg_taken`; `log1p(x)` for event counts |

### B. Entity Set Tensor (`entities`: `[B, 24, D_ent]` + `entity_mask`: `[B, 24]`)
Up to `MAX_NEARBY_ACTORS = 24` slots sorted by 3D distance (always ensure the current `target`, if any, is included and marked `is_current_target = 1.0`):

| Feature | Encoding |
| --- | --- |
| Identity & eligibility | `kind` (4-way one-hot), `hostility` (4-way one-hot: `Unknown`, `Friendly`, `Neutral`, `Hostile`), `attackable` (canonical verdict from Rust), `goal_authorized` (canonical goal/camp permission verdict from Rust), `is_current_target`, `is_group_member`, `is_goal_subject` |
| Egocentric geometry | `distance / 100.0`, `log1p(distance) / 5.0`, `delta_z / 20.0`, `sin(rel_bearing)`, `cos(rel_bearing)`, `sin(target_facing_rel)`, `cos(target_facing_rel)` |
| Melee reach & motion | `body_radius / 20.0`, `in_melee_range` (from Rust `eq_network_game::abilities::in_melee_range`), `melee_reach / 30.0` (from Rust `melee_reach`), relative approach speed, relative lateral speed |
| Combat state | `hp_pct / 100.0` (+ `hp_known`), `(actor_level - self_level) / 10.0` (+ `level_known`), `con_known` flag + `con_color` (8-way one-hot matching `ConColor`, zeroed when `!con_known`), `posture` (5-way one-hot) |
| Latest-victim aggro | `is_hitting_me` (latest victim is self), `hitting_group_member.is_some()` (latest victim is another group member; clears immediately on `Taunt`), `victim_group_member_hp_pct / 100.0` (`0` if none) |

### C. Group Roster Tensor (`group`: `[B, 6, D_grp]` + `group_mask`: `[B, 6]`)
Up to 6 party members in **deterministic order**: leader first, then in-zone members by `spawn_id` ascending, then out-of-zone members by `roster_index` ascending (**never** Python's salted string `hash()`):
- `in_zone`, `is_leader`, `hp_pct / 100` (+ known), `distance / 100`, `sin(rel_bearing)`, `cos(rel_bearing)`, `being_hit_by_any_npc`, `is_goal_assist_member`.

---

## 3. Factored Action Heads & Hard Action Masking

Every model head maps **1:1** to the structured `AgentIntent` (`locomotion` + `CombatIntent`) in [Agent architecture spec](agent-architecture-spec.md) Section 6E. Rust still validates every action at dispatch even with Python masking.

| Head | Output Space | Mapping to `AgentIntent` | Hard Action Mask |
| --- | --- | --- | --- |
| **1a. Locomotion Mode** | Categorical (`4`): `Idle`, `Steer`, `StickTarget`, `NavigateToGoal` | `Idle` -> `Idle`; `Steer` -> Head 1b; `StickTarget` -> `StickTarget { spawn_id, revision, desired_range: melee_reach * 0.8, behind: role == MeleeDps }` on current target; `NavigateToGoal` -> `NavigateTo` active camp/target/member coord. (`FaceHeading` is runtime/heuristic-only and maps to `Steer` via `applied_steer`.) | Mask `StickTarget` if no valid living target; mask `NavigateToGoal` if `!navmesh_ready` or no spatial goal/target |
| **1b. Continuous Steer** | 3-d Squashed Gaussian (`tanh`) for `(forward, strafe, turn)` in `[-1, 1]^3` (positive turns right, `turn = 1.0` = `240.0` heading units/s = `168.75°/s`) | `LocomotionIntent::Steer { forward, strafe, turn }` when Mode == `Steer` | Zero out when `posture == Sitting` or `stunned` |
| **2. Target Pointer** | Pointer logits over `[NoChange, ClearTarget, AssistMember_0..5, Entity_0..23]` | `combat.target = Some(Select / Clear / Assist)` (or `None` for `NoChange`). Rust automatically considers unknown camp candidates and explicitly engaged or assisted targets. | Mask padding slots; mask `AssistMember_i` if member not in zone or missing revision; on combat goals mask entities where `!goal_authorized` |
| **3. Auto-Attack** | Categorical (`3`): `NoOp`, `AttackOn`, `AttackOff` | `combat.auto_attack = None / Some(true) / Some(false)` | Mask `AttackOn` if target changed this tick (target-mutation barrier), or no current target with `attackable == true`, or already `auto_attack_on`, or `posture != Standing`. **Never mask `AttackOff` on a target-change tick**—mask `AttackOff` only when already `!auto_attack_on`. |
| **4. Melee Ability** | Categorical (`1 + 12`): `NoOp` or canonical `Ability` slot `0..11` | `combat.ability = None / Some(ability)` | Mask all abilities if target changed this tick; mask any slot where `!has_skill || !ready || stunned || posture != Standing` (Rust `ready` already enforces shared `Recovery::Strike` recovery and prerequisites); mask melee strikes (`Kick`, `Bash`, `Backstab`, `Frenzy`, `FlyingKick`, `RoundKick`, `TigerClaw`, `EagleStrike`, `DragonPunch`) and `Taunt` (which also uses `CombatRange` in EQEmu) unless a living `attackable` target has `in_melee_range == true`; `Mend` and `BindWound` do not require an attackable target in melee range |
| **5. Posture** | Categorical (`3`): `NoOp`, `Stand`, `Sit` | `combat.posture = None / Some(Stand) / Some(Sit)` | Mask `Stand` if already `Standing`; mask `Sit` if `auto_attack_on`, `stunned`, or any actor has `is_hitting_me` |

> **Target-mutation barrier coupling in Python:** Decode Head 2 (`Target Pointer`) before evaluating Heads 3–4. Whenever Head 2 selects `ClearTarget`, `AssistMember_i`, or a new `Entity_j != current_target`, mask `AttackOn` and all abilities to `NoOp` for that tick while **leaving `AttackOff` unmasked whenever `auto_attack_on == true`** (and Rust likewise auto-sends `attack_off` before switching to any unconfirmed/non-attackable target).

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

### Recurrent Hidden-State Lifecycle & `Steer` Spread Initialization
- Live inference keeps one `Tensor[1, 256]` per `(conn_id, agent_id)` (tracking `last_session_id` and `last_control_epoch`). Graphical and headless connections can reuse an agent number. Zero the state and reset `EventRingAccumulator` whenever `recurrent_reset` or `episode_reset` is true, when `session_id` changes, or as a second guard when `control_epoch` **rises** for the same `(agent_id, session_id)` (including on explicit handback or reconnect). Treat a **lower** `control_epoch` for the same `(agent_id, session_id)` as stale: log a warning and ignore it without resetting or mutating hidden state. Drop agent state on disconnect.
- **Training chunking:**
  - **PPO:** Store the actual initial hidden state `h_start` at the start of each chunk (`seq_len = 64–128` ticks = 6.4–12.8 s) and zero `h` internally on any `recurrent_reset` tick.
  - **BC / DAgger:** Sample contiguous `burn_in + train_len` windows (`32` burn-in ticks + `64` supervised ticks = 9.6 s) within one `episode_id`, resetting `h` on `recurrent_reset`: run the burn-in prefix with `no_grad()` to warm `h_t`, then compute loss only on valid supervised ticks in the suffix.
- **`Steer` Gaussian `log_std` initialization before PPO:** Because Stage 1 BC Huber loss supervises only `steer_mean` and leaves `steer_log_std` untrained, **reset `steer_log_std` to a fixed exploration value (`log(0.25) ≈ -1.39`, clamped during PPO to `[log(0.05), log(0.5)]`)** on both the initial PPO actor and the frozen BC-KL anchor `pi_bc` before starting Stage 3.
- **Weight initialization:** Orthogonal init (`gain = sqrt(2)` hidden, `gain = 0.01` actor logits/means, `gain = 1.0` value head).

---

## 5. Three-Stage Training Pipeline (All Phase 1 Supported)

### Stage 1 — Offline Behavior Cloning (`train_bc.py`)
1. **Datasets (`.eqtraj`):**
   - **Bootstrap heuristic set:** 500k–2M frames from `HeuristicMeleePolicy` running 6–12 concurrent headless characters across diverse local EQEmu zones (solo + 3-person group).
   - **Human demonstration set:** 20k–100k frames recorded via graphical `eq-client --record-trajectories` (local EQEmu or any human-approved server) during manual solo and group melee play (upweight human frames `3x–5x`).
2. **Causal pairing, source filtering, sidecar verification & mask hygiene:**
   - Every frame causally pairs `obs_t` with `intent` + `applied_steer` executed in `[t, t+1)`. Drop frames where `fallback_tick == true`. Training loaders require strictly contiguous `tick_id` steps (`+1`) within each `(agent_id, session_id, episode_id)` episode (while `group_episodes` allows gaps by default for diagnostics).
   - **Pre-arm pause filtering (v1 contract frozen):** Because `Owner::Paused` records `TrajectorySource::Human` only before `arm()` (later manual overrides record `HumanTakeover`), training loaders exclude `Human` frames on `Headless` hosts and in any `(agent_id, session_id)` session that also contains `Heuristic` or `Model` frames (omitting episodes composed exclusively of excluded `Human` frames). Recording-only `Graphical` sessions holding only `Human` frames remain included at `human_weight`.
   - **Atomic close-out sidecar (`<recording>.report.json`, outside v1 wire fixtures):** On clean close, the writer publishes `<path>.report.json` (`{"observation_revision": 5, "target_tie_rule_version": 3, "assists_requested": <u64>, "group_lines_spoken": <bool>, "frames": <u64>, "bytes": <u64>, "lost": <u64>, "error": null | "<short_kind>"}`) via temp file + rename. The optional `target_tie_rule_version` records the [heuristic tie rule](agent-runtime.md#target-ties) shipped with the recorder. The `assists_requested` count covers assist requests in complete recorded frames, including extra manual presses. It counts requests regardless of the answer. Older reports omit both fields (or carry legacy `confirmed_assist_steps`, which the trainer ignores) and remain readable. Revision 2 identifies observations with carried actor positions and settled forward-only speed. Revision 3 also measures the character's own velocity (`SelfObs.vel`) over the whole step since the previous decision. In revision 2, headless recordings measured only the last 50 ms frame, so it is often zero while the character moves. Revision 4 applies the pull hold to `goal_authorized` and requires an actual movement request for `self_state.status.stuck`. Revision 5 adds group mana chat signals to the puller's `goal_authorized` ("may I pull") decision while keeping the v1 frame format unchanged, and writes `"group_lines_spoken": <bool>` to `<recording>.report.json`. This mark is separate from the v1 trajectory header. Training accepts `constants.py::COMPAT_OBSERVATION_REVISIONS` (revisions **4 and 5**) unconditionally for solo and group recordings, and accepts `constants.py::SOLO_COMPAT_OBSERVATION_REVISION` (revision **3**) **only for solo recordings without a group** (any revision 3 file containing group observations is refused with a clear error). **Mixing revision 4 and revision 5 in one training dataset is allowed with a warning:** the v1 frame layout and per-tick `goal_authorized` input are identical (so existing revision 4 recordings stay reusable alongside revision 5), while the warning notes that revision 5 group recordings also reflect group mana chat pull holds whereas revision 4 group recordings do not. Training records `observation_revisions` and `observation_revision_counts` (episodes and frames per revision) in both `config.json` and `metrics.json` (and `BCTrainResult`) so every run states which revisions the model was trained on. In `eval_arena.py`, both homogeneous revision 4 and homogeneous revision 5 comparisons are accepted, while mixing different revisions inside a single comparison is refused unless `--allow-legacy-recordings` is passed. To keep mixed revision 3 solo + revision 4/5 group datasets identical across training and live serving, `FeaturizerConfig.mask_stuck = True` (default) always blanks the `stuck` input feature to `0.0` across revisions and is saved with the model in both `featurizer_config.json` and checkpoint metadata. Any other revision (older or newer) is refused, and a missing or unreadable report cannot establish eligibility. A writer that recovers from queue pressure adds an optional `gaps` array to the report. Each entry has `after_frames` (complete records before the gap, excluding losses) and `lost` (consecutive refused intervals). A gap is a hard boundary for all slots, even in a single episode. See [recording recovery](agent-runtime.md#read-the-recording). Never train across a gap. For recovery, readers verify `bytes` against file size, `frames` against parsed frames, `lost` against the sum of the gap counts (zero without gaps), `error is None`, and no stream truncation. For a recording without gap metadata, on any loss, error, count/size mismatch (such as a worker crash or un-truncated trailing partial frame), or missing/unreadable sidecar, readers can recover data through the last complete frame, drop only the final `episode_id` of each `(agent_id, session_id)` in that file, and log a warning.
   - **Exclusion sidecar (`<recording>.exclude.json`), training-value inspection, and per-slot stall safety check:** An optional `<path>.exclude.json` (`{"version": 1, "exclusions": [{"slot": <u64>, "from_frame": <u64|null>, "to_frame": <u64|null>, "from_tick": <u64|null>, "to_tick": <u64|null>, "reason": "<str>"}]}` with optional `"episode_id"`) omits bad slots or inclusive frame/tick ranges without modifying the `.eqtraj` file. When both frame (0-based file index) and tick (`tick_id`) bounds are given, the loader verifies they match the exact same frames for that slot and rejects mismatches, reversed or overlapping ranges, missing slots, zero-frame rules, or tick-only ranges without `episode_id` on a slot with multiple episodes, logging each excluded range and frame count during loading. An episode with a cut ends at the cut as **truncated (`truncated=True`, `terminated=False`)**, never as finished, and frames on either side of a gap are never joined (any frames kept after a middle cut form a separate segment with a fresh recurrent reset, held in the same train/val split as its sibling segment). Training loaders and `python -m eq_agent_trainer.dataset <file.eqtraj> [--format text|json]` also report per-slot `stuck` duration and standing-still-with-target duration (distinguishing in-melee fighting from out-of-melee stalls), verify that `self_state.vel` matches `(pos_t - pos_{t-1}) / dt` across contiguous non-jump ticks (skipping zone changes, respawns, deaths, resets, and teleports), warn with the offending slot and tick when a slot stalls or its reported speed disagrees with position deltas, and summarize per-file and per-character training value (`training_value`: fights and seconds with `>= 4` simultaneous attacking NPCs deduplicated by `spawn_id` on the shared group clock so concurrent party slots never triple-count, opponent choices while being hit with calm-within-60 and `<= 40%` HP counts, `choices_among_several`, `target_switches`, `assists`, `taunts`, `retreat_sec`, `deaths`, and `lost_frames`).
   - **Never imitate `Model` frames:** In Stage 1 and Stage 2 DAgger, when a contiguous episode window crosses from `TrajectorySource::Model(_)` into `TrajectorySource::HumanTakeover`, **`Model` frames only warm up the GRU hidden state (zero loss weight)**; compute BC/DAgger loss **exclusively on allowed `Human`, `HumanTakeover`, and `Heuristic` frames**.
   - `FaceHeading` frames from heuristics map to `LocomotionMode::Steer` supervised by `applied_steer`.
   - **Mask-forbidden human actions:** Whenever a recorded human label falls on a masked-out action, **zero that specific head's loss on that frame** (preventing `-inf` / `NaN`) and **increment `masked_human_action_count[head]`** in logs.
3. **Loss function & anchor tie-set target supervision (`targeting.py`):**
   ```text
   L_BC = w_mode  * CE(mode)
        + w_steer * Huber(steer_pred, applied_steer) * I(mode == Steer)
        + w_ptr   * MaskedWeightedSetLoss(target_ptr, S) # multi-positive over tied best-rank targets
        + w_atk   * MaskedWeightedCE(auto_attack)        # upweight AttackOn/AttackOff transitions
        + w_ab    * MaskedWeightedCE(ability)            # upweight skill fires over NoOp
        + w_pos   * MaskedWeightedCE(posture)
   ```
   - **Order-independent narrowed tie set (`compute_target_tie_set`):**
     1. Rank first (`MainTank`, `MeleeDps`, `Solo` priority tiers matching `heuristic.rs`).
     2. Under `target_tie_rule_version` `1` (and unversioned legacy recordings), a permitted present target of `best_rank` stays regardless of distance or health (`NoChange` is the only right answer; any switch away counts as a `needless_switch`). Under `target_tie_rule_version` `2` or `3`, `TankFocus` tracks helper melee swings for `5 s` and helper damage hits for `2 s` (mirroring `heuristic/focus.rs` and resetting on gaps, scope changes, and resets): when the `MainTank` is alone on its present target with no group member hit for `2 s` and no living attacker hitting a group member, any eligible `best_rank` opponent with a remembered helper swing and known HP strictly more than `5` points below the tank's current target's known HP replaces keeping the present target (narrowed by HP `+5`, distance `+2.0`, and lowest `(spawn_id, revision)` without the melee-reach filter). For `5 s` after a recording gap without an explicit reset, `MainTank` focus memory is incomplete so those ticks are omitted from target loss and target grading. Any unknown `target_tie_rule_version` is refused with an error.
     3. Only when choosing a **new** target among `best_rank` candidates, narrow sequentially (independent of list order): (1) the tank's creature (if present among `best_rank`, else keep all), (2) creatures with `in_melee_range == True` (if any, else keep all), (3) lowest known `hp_pct` keeping all within `min_hp + 5` inclusive (unknown drops if any known exists; if all unknown, keep all), (4) nearest finite distance keeping all within `min_dist + 2.0` inclusive. All candidates still remaining before step 5 (lowest `(spawn_id, revision)`) form the tie set `S`.
   - **Multi-positive set loss (`use_tie_set_loss = True`, disable with `--no-tie-set-loss`):** Recorded labels are never rewritten. When choosing a new target in `S`, `target_ptr` is supervised with `-log(sum_{k in S} p_k)` (reducing identically to standard CE when `|S| == 1`).
   - Each recording's report selects the rule, even when no shield marks appear. Rule 2 counts all qualifying hits toward the tank's two-second wait. Rule 3 excludes only `CombatHit` events marked `is_damage_shield: true` from that wait. Both rules retain the damage for rewards. Trainers limited to rules 1 and 2 reject rule 3 recordings.
   - **Kept-target switch suppression & stay audit (movement and combat losses untouched):**
     - *Switches away from a kept best-rank target and old-rule choices:* On older recordings where `present_target_keeps` is True yet a recorded `Select` or `Assist` label switches away from the kept target (`Clear` stays supervised), target loss is zeroed on that tick; flips between two members of `S` are counted as `suppressed_equal_flips` and all other switches/`Assist` away from a kept target are counted separately as `suppressed_legacy_kept_switches`. Recorded `Select` labels outside `S` (`suppressed_outside_tie_choices`) are likewise left out of target loss so the old rule is never taught. When `obs.nearby` overflows the 24-entity list and `heuristic.rs` picks a creature the model cannot observe (`unobservable_target_ticks`), the tick is left out of both target loss and targeting grading.
     - *Staying on the present target:* Staying (`NoChange`) on a permitted present target at `best_rank` is supervised and graded normally as right regardless of distance or HP, and genuinely changing away from it during a fight counts as a `needless_switch`. Diagnostic counters `stay_best_rank_outside_tie_steps` and `stay_worse_rank_steps` (expected near zero on rule recordings; triggers a warning when nonzero on tie-rule recordings) are recorded in `target_tie_audit` in `config.json` and `metrics.json` alongside informational `reported_assists_requested`.
4. **Validation split, per-action evaluation & gameplay-graded targeting bars:** Split by **complete `episode_id`** (90/10, never random frames; for multi-character group recordings, `--group-split stretch --group-stretch-sec 120` slices each group file on stretches of a clock its slots share, taken from the frame order in the file because `tick_ms` counts from each slot's own launch, so all party members during a held-out stretch move to validation together with fresh recurrent resets, and `--group-split file` holds out whole group files together when enough files are available; for reproducible cross-validation, `--split-file <manifest.json>` accepts fixed `select` (epoch-selection only) and `test` (never trained on and never used to pick `model_best.pt`) stretches with explicit `start_sec`/`end_sec` bounds, refusing overlaps between or within lists, stretches missing from the recordings or matching zero kept frames, and stretches whose boundaries cut an active fight in two, while recording the SHA-256 of every recording, exclude sidecar, and split manifest in `config.json`, and optional `--keep-epochs` saves `model_epoch_NNN.pt` after each epoch alongside `model_best.pt` so epoch-to-epoch curves can be inspected offline); log per-head accuracy, steer MSE, `masked_human_action_count`, rare-event recall (`Taunt`, `Assist`, `Sit`, target switches), per-action `support` / `predicted` / `true_positives` / `false_positives` / `recall` / `precision` / `fp_rate` (both exact tick in `action_metrics` and ±5-tick 1-to-1 matched rare single actions in `action_metrics_tol5`, matching target changes by creature `(spawn_id, revision)` identity and never crossing episode boundaries, exclusion gaps, or resets, plus `target:choice_multi` restricted to ticks with `>= 2` permitted living NPC opponents), and **gameplay-graded targeting metrics (`gameplay_target_metrics`)** split by role (`all`, `main_tank`, `helpers`) evaluated against the pre-registered acceptance bars (`passed_all` is `True` only when every bar has data and passes):
   - `wrong_rank_count == 0` with `wrong_rank_graded > 0` (never pick a strictly worse priority rank or ineligible actor; `None` when zero choices were graded)
   - `clear_choice_recall >= 0.95` (exact recall against the rule's anchor—not the recorded choice—on multi-target new-target `Select` ticks with `|S| <= 1`)
   - `missed_switches <= baseline.missed_switches` with `graded_switches > 0` (judged with ±5-tick 1-to-1 matching on non-suppressed recorded `Select`/`Assist` switch events—excluding kept-target switches and recorded switches outside the tie set—compared tick by tick against `compute_target_tie_set`; a predicted switch answers a recorded one only where the rule allows it on its own tick, so `Clear`, `Assist` beside a runner and a worse creature leave it missed; `None` when zero switch events remain)
   - `needless_switches_per_fighting_hour <= 2.0` (only real changes away from a kept present target inside fights — ignoring re-selecting the same creature or `Assist` unless the tank's creature is known and different — divided by fighting hours summed from recorded `tick_ms` differences while `auto_attack_on` or something hits the agent/group; returns `None` below 30 minutes of fighting)
   - `helpers_on_tank_target_rate >= 0.90` on `MeleeDps` new-choice ticks where the helper's own rule anchor is the tank's creature (`rule_anchor_slot == tank_slot`) once the helper can observe the fight (`hitting_group_member`, `is_hitting_me`, or a tank melee blow; picking the `MainTank`'s live target directly counts the same as `Assist`; stay ticks on the tank's creature are reported separately as `helpers_on_tank_stay_hits`/`helpers_on_tank_stay_total` so a model that never acts cannot pass, and keeping a valid best-rank target or following `tank_choice_from_obs` before the tank swings at a new target is not penalized), with tied choices (`|S| >= 2`) graded against the rule's tie set `S` and `stay_best_rank_outside_tie_steps` / `stay_worse_rank_steps` recorded as audit counts.
   - Grade only recordings made with the new target rule; if a recording itself stays on a worse-rank creature, the grading blames nobody (`stay_worse_rank_steps` flags it in the audit).
   These are reported alongside a strictly causal simple-rule baseline evaluated on the exact same valid ticks (`baseline_action_metrics`, `baseline_action_metrics_tol5`, and `baseline_gameplay_target_metrics`, also printed at the end of `train_bc`) plus peak process RSS to `metrics.json` (and TensorBoard). During evaluation, both the model and the simple baseline decode `auto_attack` and `ability` predictions under their own chosen target-mutation barrier (matching live serving, rather than peeking at the recorded trajectory's target-change flag), while supervised CE loss stays masked by the recorded trajectory. Because heuristic recordings never emit `LocomotionMode::Steer`, Stage 1 heuristic-only runs can pass `--disable-steer` (`FeaturizerConfig.allow_steer = False`), which masks out `Steer` during both training and checkpoint-loaded serving so the untrained continuous steer head is never selected.

### Stage 2 — DAgger Human-Takeover Corrections (Phase 1 Enabled)
- Watch the Stage 1 model play solo or alongside 2 headless party members in graphical `eq-client --policy ipc://127.0.0.1:PORT --record-trajectories ...`.
- On any mistake, take over immediately (`TrajectorySource::HumanTakeover` within the same `episode_id`), correct the play, and explicitly hand back.
- During fine-tuning, `Model` frames preceding the takeover warm the GRU hidden state while **loss is applied only to the `HumanTakeover` (upweighted `5x`) and `Human`/`Heuristic` frames**.

### Stage 3 — Online Asynchronous Vectorized PPO (`train_ppo.py`)
Fine-tune the Stage 1/2 checkpoint live against a local EQEmu arena or any human-approved server without stalling real-time gameplay:

- **Decoupled Two-Process Actor / Learner & Rollout-Boundary Weight Swaps:**
  - **Actor process (`serve.py`):** Holds frozen weights `policy_vN`, answers every 10 Hz `TickBatch` within the 80 ms deadline (target `<2 ms` GPU forward pass), stamps `policy_version = N` on every reply/transition, and pushes completed `T = 512`-tick rollouts to the Learner.
  - **Learner process (`train_ppo.py`):** Consumes completed rollouts asynchronously, **discards any rollout older than 1 policy version (`current_version - rollout_version > 1`)**, runs `4` PPO epochs on GPU, and writes `policy_v(N+1)` atomically.
  - **Rollout-boundary swap (all characters together):** Because strong agents can stay alive in one episode for hours without dying or zoning, the Actor swaps to the newest `policy_v(N+1)` **at every rollout boundary (`T = 512` ticks = ~51.2 s) for all characters simultaneously**—never waiting for death or zoning to pick up fresh weights.
- **Correct Fallback Masking (Off-By-One Rule):**
  - `AgentStepInput.prev_tick_fallback == true` on step `t` indicates that **step `t-1`** missed its deadline and used fallback.
  - **Rule:** Mask out **transition `t-1`** from PPO policy/value loss (keeping step `t` valid!) and break GAE accumulation across the masked gap.
  - **Required unit test:** Construct a synthetic rollout with a single `prev_tick_fallback = true` at index `t` in the middle, and assert that transition `t-1` has zero loss weight while transition `t` retains full loss weight.
- **Terminal vs. Truncation Bootstrapping (GAE):**
  - **`SelfDied` ONLY** is a true terminal state (`done_terminal = true`, bootstrap value `V_next = 0.0`). `RolloutCollector.on_terminal` accepts a terminal row only when `(session_id, control_epoch, episode_id)` matches the open buffer and `tick_id == last.tick_id + 1`; mismatched rows are logged and ignored without closing the buffer.
  - **Rollout boundary (`T = 512`), `ZoneChanged`, and disconnect/reconnect** are **truncations** (`done_terminal = false`): bootstrap with the critic's value estimate `V(s_next)` (on disconnect where `s_next` is unavailable, end the segment at the last valid step `t-1` and bootstrap `V(s_{t-1})`).
- **Long-Horizon Hyperparameters & Wall-Clock Budget:**
  - `gamma = 0.998` at 10 Hz -> effective horizon `500` ticks (**50 seconds**), `gae_lambda = 0.97`, rollout length **`T = 512` ticks (51.2 s)**, chunk `seq_len = 64–128` with saved `h_start`, clip `epsilon = 0.15`, entropy bonus `0.005`, BC-anchor KL penalty `beta_kl = 0.05 -> 0.01` (with matched fixed `std = 0.25` on `Steer`).
  - **Real-time step budget:** `N = 12–32` concurrent headless characters at 10 Hz produce `120–320` env steps/sec -> **1M steps = ~0.9–2.3 hours**, **10M steps = ~9–23 hours**. Target **1M–5M steps** of online PPO fine-tuning on top of Stage 1/2 BC+DAgger.

#### Shaped Reward Specification (Progress-Based, Zero Stalling or Avoidance Incentives)
**Rules:**
1. **No positive per-tick combat bonuses.** Charge the per-tick time cost (`-0.004/tick`) **whenever `obs.goal_has_live_target == true`** (whether actively engaged or refusing to engage!), so standing idle in front of a valid target always loses badly to fighting.
2. **Dynamic `est_target_max_hp`:** Estimate per `(spawn_id, revision)` from observed combat data: once cumulative damage seen on the target has reduced its HP by at least `5%`, set `est_target_max_hp = cum_dmg_on_target / (delta_hp_pct / 100.0)` (smoothed with EMA); prior to a `5%` drop, use a level-based fallback prior `max(20.0, 15.0 * level^1.5)`.
3. **Goal-transition potential rule:** For potential-based distance shaping `gamma * Phi(s_t) - Phi(s_{t-1})`, whenever `goal_t != goal_{t-1}` compute **both** `Phi(s_t)` and `Phi(s_{t-1})` using the **old goal** (or set shaping delta to `0.0` on the transition tick) so switching goals never creates unearned reward or penalty.

| Signal | Reward | Purpose |
| --- | --- | --- |
| Damage dealt to `goal_authorized` target | `+1.0 * (dmg / est_target_max_hp)` | Primary offensive progress (`+1.0` total per kill) |
| **`MeleeDps` rear-arc damage modifier** | `+0.25 * (dmg / est_target_max_hp)` extra *only on actual damage dealt* when `abs(target_facing_rel) > 2.0 rad` | Progress-scaled back-arc reward; zero stalling value |
| Kill bonus (`ActorDied { was_target: true }` on `goal_authorized` target) | `+2.0` | Crisp kill completion |
| Damage taken | `-0.8 * (dmg / self_max_hp)` | Mitigation, positioning, avoiding unnecessary adds |
| Self died (`SelfDied`) | `-6.0` | Strong survival boundary (true terminal `V_next = 0`) |
| Per-tick target time cost | `-0.004` per tick **whenever `obs.goal_has_live_target == true`** (engaged or not!) | Ensures fast kills beat slow kills AND every kill beats refusing to fight |
| Action feedback / local rejection errors (`TooFarAway`, `CannotSeeTarget`, `NotStanding`, `TargetPendingConfirmation`) | `-0.04` per event | Eliminates wasted swings, facing errors, and barrier conflicts |
| **`MainTank` aggro loss penalty** | `-0.02` per tick while any active engaged hostile NPC has `hitting_group_member.is_some()` (latest-victim tracking; clears immediately on `Taunt`) | Motivates immediate `Taunt` without making a brief stray hit worse than refusing to fight |
| **`MeleeDps` aggro penalty** | `-0.02` per tick while `is_hitting_me` (latest-victim tracking) and tank is alive/in zone | Discourages pulling/holding aggro off the tank |
| **Goal: `MoveTo` / `HoldCamp` / `FollowMember`** | Potential shaping `gamma * Phi(s') - Phi(s)` with `Phi(s) = -0.02 * clamp(dist_to_goal, 0, 100)` (evaluated on old goal across transitions); `-0.01`/tick outside `HoldCamp.radius` (when not chasing a fleeing engaged mob) or `FollowMember.distance + 10`; `+0.5` one-time arrival completion for `MoveTo` | Enforces camp/follow/travel obedience without farming |
| **Goal: `EngageTarget` / `AssistMember` / `HoldCamp`** | Damage/kill rewards apply **only** to `goal_authorized == true` actors; unauthorized targets earn `0` offensive reward | Enforces strict target & `CampFilter` obedience |
| **Goal: `Rest { target_hp_pct }`** | `+0.6 * max(0, hp_pct' - hp_pct) / 100` while `posture == Sitting` and below `target_hp_pct`, plus `-0.002`/tick while still below `target_hp_pct` | Progress-based regen (`0.6 < 0.8` damage cost, so losing HP to farm rest is strictly net negative; sitting regens ~3x faster than standing) |
| **Goal: `Idle`** | `-0.005` per tick if moving unnecessarily | Keeps idle agents calm |
| Smoothness regularization | `-0.005 * ||steer_t - steer_{t-1}||^2` | Keeps movement smooth and player-like |

#### On-Paper Sanity Check (`gamma = 0.998` at 10 Hz, Verified Numerically)
Every role strictly prefers a fast clean kill over a slow bloody kill, **and strictly prefers a 60-second kill with 40% HP lost (even with a brief aggro loss) over refusing to engage**:

| Scenario (`gamma = 0.998`) | Discounted Damage | Discounted Kill (`+2.0`) | HP Lost (`-0.8`) | Time Cost (`-0.004/tick`) | Aggro Penalty | Total Return |
| --- | --- | --- | --- | --- | --- | --- |
| **Solo / MainTank** — Fast kill (15 s = 150 ticks, 0% HP lost) | `+0.86` | `+1.48` | `0.00` | `-0.52` | `0.00` | **`+1.83`** |
| **Solo / MainTank** — Fast kill (15 s, 20% HP lost, 1.5 s aggro loss -> `Taunt`) | `+0.86` | `+1.48` | `-0.14` | `-0.52` | `-0.30` | **`+1.39`** |
| **Solo / MainTank** — Slow kill (60 s = 600 ticks, 0% HP lost) | `+0.58` | `+0.60` | `0.00` | `-1.40` | `0.00` | **`-0.21`** |
| **Solo / MainTank** — Slow kill (60 s, 40% HP lost) | `+0.58` | `+0.60` | `-0.19` | `-1.40` | `0.00` | **`-0.40`** |
| **Solo / MainTank** — Slow kill (60 s, 40% HP lost, 1.5 s aggro loss) | `+0.58` | `+0.60` | `-0.19` | `-1.40` | `-0.30` | **`-0.70`** |
| **Solo / MainTank** — **Never engages / infinite stalling** | `0.00` | `0.00` | `0.00` | `-2.00` | `0.00` | **`-2.00`** |
| **MeleeDps (rear arc)** — Fast kill (15 s, 0% HP lost, tank holds aggro) | `+1.08` | `+1.48` | `0.00` | `-0.52` | `0.00` | **`+2.04`** |
| **MeleeDps (rear arc)** — Slow kill (60 s, 40% HP lost, tank holds aggro) | `+0.73` | `+0.60` | `-0.19` | `-1.40` | `0.00` | **`-0.25`** |
| **MeleeDps** — **Never engages / infinite stalling** | `0.00` | `0.00` | `0.00` | `-2.00` | `0.00` | **`-2.00`** |

---

## 6. Local EQEmu / Human-Approved Eval Arena & Multi-Run Protocol

Standardize `eval_arena.py` on fixed, repeatable local EQEmu fixtures (or fixtures on a human-approved server):

- **Fixed fixtures:** Fix exact character level, class, equipment, zone, `CampFilter`, and spawn table for each benchmark. Use a local EQEmu server-side Lua/Perl controller (or the controller on a human-approved server; never agent GM commands) to reset state cleanly between runs.
- **Multi-run statistical rigor:** Run **at least 5 independent trials** (distinct seeds / spawn timings) for **both** the candidate checkpoint and `HeuristicMeleePolicy`. Report **mean ± std** (and median / IQR). Call a checkpoint better **only when the gain clearly exceeds run-to-run spread** (e.g., non-overlapping 95% bootstrap confidence intervals across the >=5 runs).

| Benchmark | Roster & Setup | Duration x Runs | What It Tests |
| --- | --- | --- | --- |
| `solo_flat_melee` | 1 melee fighter (fixed level/gear) | 10 min x >=5 | Target acquisition, `in_melee_range`, facing, auto-attack, `Recovery::Strike` cadence |
| `solo_fleeing_and_obstacles` | 1 melee fighter | 10 min x >=5 | Chasing fleeing mobs around walls/trees/doors via `Steer` / `StickTarget` / `NavigateToGoal` |
| `solo_adds_and_rest` | 1 melee fighter (`GoalSource` `HoldCamp` <-> `Rest`) | 15 min x >=5 | Switching targets on adds, `Rest` sitting recovery, death/respawn recovery |
| `group_tank_2dps` | 1 `MainTank` + 2 `MeleeDps` (**group pre-formed by runner harness** before clock start; supports 1 graphical + 2 headless or 3 headless) | 15 min x >=5 | `/assist`, `Taunt` on aggro loss, rear-arc DPS positioning, `HoldCamp` discipline |
| `nav_follow_and_moveto` | 1 leader + 1 follower (`FollowMember`), plus sequential `MoveTo` waypoints around obstacles/doors | 5 min x >=5 | `FollowMember` spacing & obstacle nav, `MoveTo` arrival & `goal_compliance_pct` |

### Tracked KPIs (Logged to `eval_report.json` + TensorBoard)
- **Combat effectiveness:** `kills_per_hour`, `mean_ttk_sec`, `deaths_per_hour`, `dmg_taken_per_kill`.
- **Goal obedience:** `goal_compliance_pct` (explicitly covering `HoldCamp`, `EngageTarget`, `AssistMember`, `Rest`, `FollowMember`, and `MoveTo`).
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
1. **Batched GPU inference server (`serve.py`):** Loads `model_best.pt` (`weights_only=True`), runs one synthetic warm-up inference pass (`PolicyServerEngine.warmup`) before binding/accepting TCP connections so the first live tick never pays device/kernel initialization latency, and serves `ipc://127.0.0.1:PORT` (`TickBatch` -> `ActionBatch`) for both graphical `eq-client` and multi-session `ma-headless` simultaneously.
2. **Embedded CPU ONNX (optional):** Load `model_best.onnx` directly inside `eq-client-agent` (`ort`) for zero-Python single-client deployments.
3. **Phase 2 Co-Hosted Tier 2 LLM:** Because Tier 1 uses ~0.9M params (<10 MB VRAM including activations), the same 32 GB GPU easily co-hosts a Tier 2 local LLM (1.5B–8B quantized) running asynchronously at ~0.2–0.5 Hz to issue `GoalDirective`s and `SocialAction`s while Tier 1 handles 10 Hz combat.

---

## 8. Implementation Checklist for the Training Team (`#1719`)

Build `tools/agent-trainer/` in this order so work proceeds in parallel with `#1718` via shared golden fixtures:

1. **Environment & lock file:** Create `tools/agent-trainer/pyproject.toml`, a pinned lock file for Python 3.12+ (pinned to 3.13) + **current stable PyTorch with CUDA 13 (2.16+ / `cu132`)**, `.gitignore` for `runs/`, `*.eqtraj`, `*.pt`, and `*.onnx`, and a GPU smoke test verifying Blackwell (`sm_120`) BF16 execution.
2. **Shared golden fixture tests (`tests/test_schema_fixtures.py`):** Deserialize and round-trip all `crates/eq-client-agent/fixtures/v1/*.msgpack` files (comparing decoded values with float tolerance `rel=1e-5`, not raw bytes; verifying `EQTRJ001` header, `PROTOCOL_VERSION`, `OBS_SCHEMA_VERSION`, `CombatIntent`, `ActionOutcome`, `CampFilter`, `episode_id`, `episode_reset`, `recurrent_reset`, `fallback_tick`, `applied_steer`).
3. **Async IPC server (`serve.py` / `ipc_server.py`):** Implement the length-prefixed named-map MessagePack loopback server with `TCP_NODELAY`, per-`(session_id, agent_id)` GRU hidden-state tracking (`recurrent_reset` clearing), `(session_id, agent_id, control_epoch, tick_id)` echoing and the acting model’s `policy_version`, rollout-boundary weight hot-swap for all characters together, and fault-injection mode.
4. **Dataset & Featurizer (`dataset.py`, `featurizer.py`):** Implement `.eqtraj` loading, egocentric/entity-set tensorization (12-slot `Ability`, `in_melee_range`, `melee_reach`, `Hostility`, `con_known`, `attackable`, `goal_authorized`, deterministic group order by `spawn_id`/`roster_index`, **no absolute heading**), rolling `EventRing` + outcome aggregator, and hard action masks (preserving `AttackOff` across target changes). Unit-test NaN-freedom, mask validity, and exact translation + yaw-rotation invariance.
5. **Model & Latency Benchmark (`model.py`):** Implement the ~0.9M-param Entity-Attention + GRU Actor-Critic with 4 locomotion modes (`Idle`, `Steer`, `StickTarget`, `NavigateToGoal`) and measure `p50`/`p95`/`p99` latency for `B = 1, 6, 32, 64, 128` (reporting serialization, loopback, inference, and end-to-end separately).
6. **Stage 1 BC & Stage 2 DAgger (`train_bc.py`):** Implement `32 + 64` burn-in/supervised chunking within `episode_id`, zero loss on `Model` frames (warm-up only), masked multi-head loss with per-head masked-human-action dropping & `masked_human_action_count` logging, `HumanTakeover` upweighting, episode-level 90/10 split, `weights_only=True` checkpoints, and TensorBoard logging.
7. **Stage 3 Async Vectorized PPO (`train_ppo.py`) & Arena Eval (`eval_arena.py`):** Implement decoupled Actor/Learner with rollout-boundary swaps and `policy_version` staleness rejection (`>1` version dropped), fixed initial `steer_log_std = log(0.25)`, `gamma = 0.998`, `T = 512`, true-terminal-only `SelfDied` (`V_next = 0`) vs. truncation bootstrapping, **transition `t-1` fallback masking** (with unit test for a single missed tick in the middle), dynamic `est_target_max_hp`, old-goal potential shaping across goal changes, unit tests verifying fast-kill > 60 s/40% HP kill > never-engages for every role, and >=5-run `eval_arena.py` covering all 5 benchmarks (including `nav_follow_and_moveto`).
8. **ONNX Export (`export_onnx.py`):** Export single-step `(obs_tensors, h_in) -> (action_outputs, h_out)` to ONNX and verify numerical parity against PyTorch (`max_abs_diff < 1e-4`).
