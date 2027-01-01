# Agent Control Architecture Spec (Living-Server Hybrid Agents)

**Current server restriction.** Per-run approval for public servers is still
planned. Until it is implemented, both `ma-headless` and the graphical client
in policy or recording mode refuse public servers.

[Documentation index](README.md) · [Architecture](../ARCHITECTURE.md) · [Agent training spec](agent-training-spec.md)

> **Target Vision:** A living private EQEmu server populated by many concurrent AI agents that behave like real players—claiming camps, fighting solo and in groups, farming items, zoning, and socializing—driven by a **two-tier hybrid AI stack** (a small, fast locally trained tactical model + a slower strategic/social planner).
>
> **Core Phase 1 Requirement:** Watch one character play in the **graphical client** alongside **headless party members**, take over immediately with manual input, and explicitly hand control back—with both hosts sharing the same gameplay mechanics, `HeuristicMeleePolicy`, trained IPC policies, rule-based Phase 1 `GoalSource`, and causal `.eqtraj` recording.
>
> **Phase 1 Scope:** Solo and group **melee combat** (`Solo`, `MainTank`, `MeleeDps`: engage, position/face/chase, auto-attack, melee abilities, `/consider`, `/assist`, adds/fleeing, sit/stand regen, death/respawn recovery) on **local private EQEmu or any human-approved server** (including the previously protected Project 1999, TAKP, Quarm, and public EQEmu servers, with explicit human approval at all times), plus graphical takeover/handback (`HumanTakeover` DAgger capture), multi-session headless execution, and async batched IPC.
> **Deferred to later milestones (proposed after Phase 1; order not decided yet):** `Puller` role, looting, trading, spellcasting, fixed Rust bank/merchant/trade/quest routines, and the Tier 2 strategic/social LLM planner.
>
> **Compatibility Policy:** `v0.2.0-rc.2` is cut and contains an early, off-by-default preview of agent control, but **we require no backwards compatibility for that preview surface**—scrap and replace it cleanly rather than keeping deprecation shims.

---

## 1. Executive Summary & Team Ownership

The repository already has strong foundations for authentic agent play:
- Real Titanium/EQEmu wire fidelity (`eq-network`) and canonical melee rules (`eq_network_game::abilities::Ability`, `Recovery`, and `in_melee_range`).
- Engine-free world state (`eq-client-core`) and player movement simulation (`eq-client-movement`).
- Engine-free zone collision and navigation meshes (`CollisionWorld` and `navmesh::SizedMeshes` in `eq-client-core::movement`).
- Explicit, non-toggling command semantics (`attack_on` / `attack_off`, revision-pinned spawn identities, and `ClientWorld`/`Outbox` request tracking).

The former agent control stack combined `apps/ma-agent` with file exchange in both clients.
- One blocking action at a time went through `status.json` and `request.json`.
- Stationary resident profiles and daily turn quotas targeted a different cadence from real-time combat.
- The old `ma-headless` disabled movement in zones with water or doors, refused `attack_on` while moving and exited on zone transfers.

### Implementation Ownership & Authoritative Schema

| Team | Owns |
| --- | --- |
| **Rust Runtime Team (`#1718`)** | Prerequisite `eq-network` PR (`Deserialize` on `Ability`/`ConColor` + `melee_reach`), `crates/eq-client-agent` (authoritative Rust schema, Phase 1 `GoalSource`, & **golden fixtures** in `crates/eq-client-agent/fixtures/v1/`), incremental engine-free movement/pursuit extraction, shared gameplay validation & outcome tracking, multi-session `apps/ma-headless`, graphical `eq-client` agent execution (`--policy`, takeover/handback, HUD goal selector, `--record-trajectories`), `HeuristicMeleePolicy`, async IPC client, and final cleanup PR retiring obsolete agent code. |
| **ML / Training Team (`#1719`)** | `tools/agent-trainer/`, Python compatibility tests against `crates/eq-client-agent/fixtures/v1/`, egocentric tensor featurization, Entity-Attention + GRU model, Stage 1 BC / Stage 2 DAgger / Stage 3 async PPO trainers, `serve.py` inference server, multi-run local arena evaluator, and ONNX export. |

Because both teams test against the same versioned golden fixtures in `crates/eq-client-agent/fixtures/v1/`, both can implement in parallel before either side is complete.

---

## 2. Keep, Carry Over, Scrap, and Open PRs on Hold

### Keep Intact (Do Not Break)
- **Ordinary player scripting (`eqscript`) and `--script-control`:** Testers and nightly runs depend on `--script-control` (`start`, `stop`, `status`, `runbook_start`, `runbook_result`, `runbook_export`) and ordinary UI/script regression tests. Keep `eqscript` completely independent of the new agent runtime. **Explicitly keep:**
  - `crates/eq-client-script/src/control/files.rs`
  - `crates/eq-client-script/src/control/runbook.rs`
  - `crates/eq-client-script/src/control/protocol.rs` (for `start`, `stop`, `status`, and `runbook_*`)
  - The graphical `--script-control` execution/runbook harness and ordinary scripting/UI regression tests currently bundled with agent test suites.
- **`eq-network` + `eq-client-core` + `eq-client-movement`:** Real protocol, world reduction, collision/navmesh, explicit non-toggling commands, and `ClientWorld`/`Outbox` request tracking ("sent ≠ accepted").
- **Human input detection in graphical `eq-client` (`player_input_revision`, `player_active`):** Currently lives inside `crates/eq-client-render/src/script/control/agent.rs`—**move this input detection into a non-script shared input/agent module first** before removing `agent.rs` so Phase 1 graphical takeover keeps working cleanly.

### Carry Over From Merged Agent Work (Before Removal)
Keep the currently merged agent code on `main` until the new runtime is ready, then remove the obsolete scaffolding together in one cleanup PR. Review and carry forward both gameplay logic and relevant regression tests from merged PRs (`#1701`, `#1710`, `#1711`, and the existing graphical/headless stacks):
- **Actor identity & invitation-ID validation (`#1701`):** Revision-pinned `(spawn_id, revision)` and `invitation_id` checks at dispatch.
- **Ordered gameplay events & resource observation (`#1711`):** Carry forward the ordered change capture from `crates/eq-client-script/src/control/events.rs`, `observe/perception.rs`, and the event journal wiring from `crates/eq-client-render/src/online.rs` into `eq-client-agent`.
- **Distance-ordered nearby actor filtering & visibility checks (`#1710`):** Flat top-24 list (dropping pagination).
- **Existing movement, approach, combat, group evidence, ability checks, action outcomes, headless session wiring, and background zone loading** (and their regression tests, separated cleanly from obsolete MCP tests).

### Scrap in One Cleanup PR (Once Replaced)
Remove only the obsolete agent-control scaffolding (leaving `--script-control`, `eqscript`, moved input-detection, and ordinary UI/script tests green):
- **`apps/ma-agent` in full:** MCP stdio server (`mcp.rs`, `control.rs`, `exchange.rs`), stationary `Resident` policies (`policy.rs`), daily-quota `Population` scheduler (`policy/population.rs`, `residents.rs`), `ma-evaluate`, `COVERAGE.md`, and `PERSONALITIES.md`.
- **Agent-only parts of `crates/eq-client-script/src/control/`:** `action.rs`, `observe.rs`, `packs.rs`, `party.rs`, `play.rs`, `events.rs` (after porting to `eq-client-agent`), `nearby_cases.rs`, the `act` and `enter_world` operations in `protocol.rs`, `EQ_AGENT_CONTROL`, and `crates/eq-client-script/tests/control_inventory.rs`.
- **Agent-only parts of `crates/eq-client-render`:** `crates/eq-client-render/src/script/control/agent.rs` (after extracting takeover input detection), `battle.rs`, `observe.rs`, and the obsolete agent event-journal hooks in `crates/eq-client-render/src/online.rs`.
- **Obsolete documentation sections:** Remove the old direct-agent/MCP sections from `docs/development.md` and `docs/scripts/control.md` (keeping `--script-control` documentation intact).
- **Obsolete CI checks in [`.github/workflows/lint.yml`](../.github/workflows/lint.yml):** Remove the `control_inventory` and `mcp::tests::coverage` test steps in the same cleanup PR.
- **Single-admission/file-bridge guards in `apps/ma-headless`:** The 4 Hz `status.json`/`request.json` file exchange, the blanket movement ban on zones with water/doors, refusing `attack_on` during movement, and terminating on zone transfer.

### Earlier work

Client #1713 and #1717 closed without merging. The shared runtime will provide pursuit and assist. The SDK merged #708 and #709 for observed item and exchange checks.

---

## 3. Prerequisites, Server Approval, Movement Extraction & Graphical Control

### A. Prerequisite 1: Small `eq-network` PR
Before `crates/eq-client-agent` compiles, land one small `eq-network` PR and repin `eq-client` to it:
1. Derive `Deserialize` on `eq_network_game::abilities::Ability` and `eq_network_game::combat::ConColor` (both currently derive `Serialize` only).
2. Expose `abilities::melee_reach(own, target)` in EQ units. Share the squared ground reach calculation with `in_melee_range` so rounding the distance to a float cannot move the gameplay boundary.

### B. Prerequisite 2: Extract Route Walking & Target Pursuit Across Multiple PRs
While `CollisionWorld` and `navmesh::SizedMeshes` are already engine-free in `eq-client-core::movement`, **the high-level route walker and target-chasing/approach code still lives inside `eq-client-render`** (~2,194 lines across four files), alongside **648 lines** of separate headless motion code:
- `crates/eq-client-render/src/script/walking.rs` (877 lines)
- `crates/eq-client-render/src/script/continuing/walk.rs` (648 lines)
- `crates/eq-client-render/src/script/guiding.rs` (475 lines)
- `crates/eq-client-render/src/script/chase_route.rs` (194 lines)
- Plus replacing `apps/ma-headless/src/host/motion.rs` (421 lines) and `apps/ma-headless/src/host/motion/frame.rs` (227 lines) with the shared implementation.

Plan this ~2,842-line refactor across **several focused PRs** rather than one monolith:
1. **PR 1:** Extract pure waypoint-following, navmesh path replanning, and stuck detection into `eq-client-movement` (or `eq-client-core::movement`) with unit tests, and point `eq-client-render` at it.
2. **PR 2:** Extract target pursuit / `StickTarget` steering (including `chase_route.rs` and `guiding.rs`) into the shared engine-free crate with unit tests.
3. **PR 3:** Wire the multi-session `ma-headless` runner to the shared implementation and retire the duplicate `apps/ma-headless/src/host/motion.rs` + `motion/frame.rs` code.

### C. Human-Approved Servers & Complete Recording Privacy (Replacing `EQ_AGENT_CONTROL`)
- **Server approval (both hosts):**
  - Project 1999, TAKP, Quarm, and public EQEmu servers are fine to support, develop for, and connect to. Do not refuse to develop for them. Connecting to one of these previously protected servers is allowed, but **requires explicit human approval at all times** for every connection and session. Otherwise, `apps/ma-headless` may use any EQEmu-compatible server, including a local EQEmu on loopback `127.0.0.1` / `::1` or a private-local endpoint.
  - **How hosts require per-run approval:** `apps/ma-headless`, graphical `eq-client --policy ...`, and `--record-trajectories ...` refuse any server outside the local network (Project 1999, TAKP, Quarm, or any public EQEmu server) unless the person explicitly names that server for this one run (e.g., via an explicit per-run CLI argument or interactive confirmation)—**never** from a saved settings file or an environment variable. `--policy-autostart` cannot grant that approval. Development and synthetic tests for these servers need no approval; only the live connection does.
- **Complete PII stripping in `.eqtraj` by default:** Even on a local or human-approved server, `.eqtraj` recordings strip **every** player name and chat string before serializing (unless an explicit local-only `--record-debug-text` flag is set):
  - `ActorObs::name` -> `""`
  - `GroupMemberObs::name` -> `""`
  - `PendingInviteObs::inviter` -> `""`
  - `CampFilter::allowed_names` and `CampFilter::excluded_names` -> empty lists in the recorded goal. Live targeting still uses both lists.
  - `AgentEvent::Chat` -> dropped
  - `SocialAction::Chat { target, text, .. }` -> dropped (or `target: None, text: ""`)
  - **Required unit test:** Write a populated `TrajectoryFrame` containing player names, inviter name, incoming `AgentEvent::Chat`, and outgoing `SocialAction::Chat` to a `.eqtraj` buffer with default settings, and assert that **none** of those strings appear anywhere in the serialized bytes.

### D. Phase 1 Rule-Based Goal Source (`GoalSource` in `crates/eq-client-agent`)
The [shared goal rules](../crates/eq-client-agent/src/goal.rs) take an already resolved directive and evidence for one admission. Project each NPC's latest victim before updating the goal, including attackers outside the nearby list. Use the active directive to check candidates and assess targets before removing names for a recording. The library makes no requests and adds no controls to either host on its own.

Because the Tier 2 LLM planner is deferred to Phase 2+, **Phase 1 needs a lightweight, deterministic rule-based `GoalSource` in Rust** shared by both graphical `eq-client` and `ma-headless`:
- **CLI initialization (both hosts):** Accepts an initial goal on launch, e.g.:
  - `--goal hold-camp:x,y,z,radius,role` (with optional `--camp-allow-neutral`, `--camp-max-con white`, `--camp-allow-name ...`, `--camp-exclude-name ...`)
  - `--goal assist:member_name,role`
  - `--goal follow:member_name,distance`
  - `--goal move-to:x,y,z,stop_radius`
  - `--goal idle`
- **Automatic `HoldCamp` <-> `Rest` hysteresis:** Configurable thresholds (`--rest-below 50 --rest-until 90`, defaults `50%` / `90%`):
  - Transitions from `HoldCamp` (or `AssistMember` when out of combat) to `Rest { target_hp_pct: rest_until }` when `hp_pct < rest_below` **and** no actor has `is_hitting_me` **and** no groupmate is actively being hit by an engaged camp mob (`!in_combat`).
  - Transitions back to the base goal immediately once `hp_pct >= rest_until` **or** immediately if any actor hits `self` (`is_hitting_me == true`).
  - For the built-in rules in `ma-headless`, own mana as a percentage of its calculated maximum counts like `hp_pct`, and the lower of the two decides. The server restores mana every six seconds, so mana that hasn't changed for 30 seconds is full even below the calculated maximum, down to a quarter of it. The same percentage decides whether a caster says "ready" or "low mana, hold pulls" in group chat. Unknown inputs and classes without mana leave the health rule alone. The v1 observation carries no mana, so a policy server's characters rest for health only.
- **Finishing a fight.** On `HoldCamp` or `AssistMember`, a recent melee attack on the character or a groupmate, or melee damage dealt by the character, can keep a fight active past the five-second victim window. Rust keeps both `attackable` and `goal_authorized` for the same living NPC while the pursuit is safe. Friendly NPCs, merchants and player pets remain protected. An active pursuit prevents rest.
- **Headless logout.** At time up, close the last hunting interval and identify the slot in the report's `time_limit_slots` list. Exclude finishing and logout from the recording. Local defense keeps the party up for confirmed attacks and the same active pursuits that interrupt rest, without pulling new targets. After 90 seconds, stop pursuing and request a safe walk to a fixed point up to 24 units away from the opponent. Fight any opponent still hitting the party first. A blocked withdrawal keeps camping on hold. A confirmed death or replacement retires the old opponent. A hit during preparation brings the group back to defense. Retry once the group is quiet and 5 seconds after the interruption, whatever ended the camp. Never retry a camp whose logout was already sent, or one that was refused. Allow 180 seconds from time up for fighting, withdrawal and starting camps, however often one is interrupted. The last camp submitted in that time keeps its reply wait of up to 60 seconds, without standing up for others or trying again.
- **Pull hold (revision 4).** An explicit tag starts the hold. Each member binds the tagged NPC and adds that swing at the puller to its own local spawn revisions. The final veto clears `goal_authorized` after pursuit and before target counting, including live reply checks. Victim evidence remains visible. Held creatures do not interrupt rest unless they strike that character, start pursuit, or change the return phase. Only the returning puller yields self-defense. Entry into camp or an attack on another member releases the tank for that creature. Other members wait for its first tank swing (including a miss), at most four seconds, with immediate release for self-defense or no living tank. End the hold if the puller dies, disappears, falls below 30% health, makes no progress outside the camp circle for five seconds, or reaches 60 seconds from the tag.
- **Walking evidence (revision 4).** A stale blocked route or motion sample cannot set `stuck` without recent applied forward or strafe input. Turning in place and waiting in melee range do not qualify.
- **Deep water.** A crossing must serve the assigned point, camp or group member (including its spawn revision). Raw steering and pursuit of opponents cannot authorize one. The shared air counter supplies the remaining seconds even when the gauge is hidden. A planned dive can spend up to half that time at the slower granted swim speed. Unknown air or a missing swim grant blocks a crossing. Confirmed water breathing removes the air limit. A stranded swimmer under active control can seek the nearest reachable bank and surface while waiting. A known zero balance permits surface routes without a dive. An arrived swimmer treads water while follow or travel remains active. Air ticks update the next search budget without cancelling a search or resetting the bank list. Agents can sit while wading, and can face and defend against an attacker in water. The player's own swim depth at the opponent's feet limits fresh targets and pursuit. An idle agent with a goal swims upward only while its head is underwater. During logout the headless host can request upward strokes until the head clears the water or progress stalls.
- **Fleeing opponents.** The [pursuit rule](../crates/eq-client-agent/src/goal/chase.rs) checks for at most 25% health, outward horizontal velocity and no current victim. Damage dealers switch directly to the runner and resume assisting after it dies. The main tank first protects groupmates under attack, then defends itself, then finishes an eligible runner before starting a fresh fight. Movement alone does not identify an attacker. A wounded stranger moving away is insufficient evidence of a fight. A former opponent that runs through the camp may be finished there under the ordinary camp rules.
- **Route waits.** Recheck a direct walk to melee range on each pursuit tick. Turn toward the opponent and hold position while a detour is pending. The shared headless workers keep only the latest queued request per slot and spend at most 1,500 expansion steps on the first search for a place. Each further search for the same place doubles that after it ran out, up to 24,000. A search can return a partial path. If it brings the character no closer, the waits between searches grow from half a second to 16 seconds. Diagnostics include the slot, endpoints in movement coordinates, queue depths, wait and run times, steps, cancellations and budget exhaustion. A continuous wait of one second gets a separate warning.
- **Chase limits.** Measure from camp center, adding the camp radius, or from the bound assist member. Start within 120 units beyond that reference and break off beyond 150. Beyond either limit, a fighter can turn in place and strike a fleeing opponent it was already fighting while the opponent remains in melee reach. This grants no extra walking distance. Stop below 20% own health. While another opponent attacks, finish a runner within 30 units, and below 40% own health only one still in melee range. After ten seconds without a hit or measurable progress, leave the runner alone for 60 seconds unless it strikes again. Measure progress from the distance at which the flight is first seen. A new engagement needs fresh combat evidence.
- **Melee positioning.** A rear request from either policy yields to a target hitting the character. Wait three more seconds after that victim evidence clears before circling back. The movement driver approaches the rear in short arcs at melee distance.
- **Graphical `eq-client` goal control:** An opt-in Phase 1 **Agent HUD bar/panel** (visible when launched with `--policy`) lets the player inspect the active `GoalDirective`, switch goals at any time (**Hold Camp Here**, **Assist Current Target**, **Follow Current Target**, **Engage Current Target**, **Rest**, **Idle**), and toggle **Arm / Handback**.

### E. Graphical Client Agent Execution, Immediate Takeover & Explicit Handback (Phase 1)
1. **Startup & Arming:** Launch graphical `eq-client` with `--policy heuristic` or `--policy ipc://127.0.0.1:PORT` (plus optional `--record-trajectories <path>`). Any server is allowed; a server outside the local network requires explicit per-run human approval naming that server (never from saved settings, an environment variable, or `--policy-autostart`). Starts **disarmed (`Paused`)** by default until explicitly armed via HUD button/hotkey (or `--policy-autostart` for unattended local tests).
2. **Immediate Manual Takeover:** Any genuine manual player input (`player_input_revision` advance or `player_active == true`, moved out of `script/control/agent.rs` into the shared input owner—keyboard, mouse button, or wheel; mouse hover alone does not take over) **immediately** triggers takeover on that frame:
   1. Set active locomotion to `LocomotionIntent::Idle` and release all agent-held movement inputs.
   2. Cancel all queued/unsubmitted `CombatIntent` and `SocialAction` commands.
   3. Increment **`control_epoch: u64`** so any in-flight IPC `ActionBatch` reply stamped with the old `control_epoch` is **discarded silently**.
   4. Leave commands already handed to `eq-network` honestly tracked as `Sent` until `ClientWorld` settles them (never fabricate cancellation or replay).
   5. Switch trajectory recording source immediately to **`TrajectorySource::HumanTakeover`** (keeping the same `episode_id` so combat context leading into the takeover stays intact for DAgger).
3. **Explicit Handback:** Control **never** returns automatically on key release or idle timeout. The player triggers **Handback** via the Agent HUD button or hotkey:
   1. Wait for a **fresh post-handback `AgentObservation`** strictly newer than the last manual input frame.
   2. Increment `control_epoch` and set **`recurrent_reset = true`** on the next `AgentStepInput` (resetting the GRU hidden state cleanly while keeping `episode_id` continuous).
   3. Resume dispatching `TickBatch` / `HeuristicMeleePolicy` and switch recording source back to `Model(...)` / `Heuristic`.

---

## 4. Target Architecture & Shared Gameplay Layer

```mermaid
flowchart TB
    subgraph Server["EQEmu Server"]
        EQ["World / Zone Servers (Local or Human-Approved)"]
    end

    subgraph Shared["Shared Engine-Free Core (eq-client-agent + eq-client-core + eq-client-movement)"]
        Core["GoalSource + AgentObservation + ActionValidation + OutcomeTracker + Causal Recorder + HeuristicMeleePolicy"]
        ZCache["Shared ZoneAssets (Arc): CollisionWorld + SizedMeshes NavMesh + Extracted Pursuit/Route"]
    end

    subgraph Hosts["Two Hosts, Identical Gameplay Rules"]
        GFX["Graphical eq-client (per-frame movement, 10 Hz policy beat)\n--policy heuristic|ipc://... + HUD Goal/Handback + Immediate Takeover"]
        HL["Multi-Session ma-headless (20 Hz movement, 10 Hz policy beat)\nShared Arc<ZoneAssets> per zone"]
    end

    subgraph Brain["Two-Tier Hybrid AI (Local GPU / CPU)"]
        Fast["Tier 1: Fast Tactical Policy (10 Hz)\n~0.9M Entity-Attention + GRU\nAsync batched IPC (target <2 ms GPU)"]
        Slow["Tier 2: Strategic & Social Planner (Phase 2+)\nEvent-driven GoalDirective + SocialAction"]
        Slow -->|"GoalDirective"| Fast
    end

    EQ <--> GFX
    EQ <--> HL
    Core <--> GFX
    Core <--> HL
    ZCache --> GFX
    ZCache --> HL
    GFX <-->|"Async Batched IPC (127.0.0.1)"| Fast
    HL <-->|"Async Batched IPC (127.0.0.1)"| Fast
    Core <--> Slow
```

---

## 5. Action Ordering, Gameplay Validation & Outcome Attribution

**Core rule:** **Rust always enforces all gameplay rules at dispatch**, even when Python masks invalid actions.

### A. Channel Ordering, Auto-Attack Safety & Target-Mutation Barrier

The [heuristic melee policy](../crates/eq-client-agent/src/heuristic.rs) makes one decision from the observation. The [action arbiter](../crates/eq-client-agent/src/arbitrate.rs) checks that decision against a fresh observation before handing each request to a host. Both observations must belong to the same character and admission. Even an idle decision stops a running attack if the selected actor changes or loses authorization. A failed safety stop blocks retargeting. An assist or target change holds target-dependent attacks until the host supplies a matching receipt and the policy makes another decision. A timeout keeps that hold until an explicit selection or clear reconciles. [Outcome tracking](../crates/eq-client-agent/src/outcomes.rs) attributes each receipt to its original tick and command sequence.

The [dispatch adapter](../crates/eq-client-agent/src/dispatch.rs) submits [ordinary client commands](../crates/eq-client-agent/src/commands.rs) through the outbox. The host reports every successful manual and scripted submission in order and supplies each world update immediately after applying it. The [receipt book](../crates/eq-client-agent/src/receipts.rs) uses those inputs to distinguish agent requests from human actions. When replies lack a request number, the adapter requires one ordered reply per request and withholds confirmation for ambiguous overlaps. An assist answer names a candidate. Only the matching follow-up selection can [establish the assisted target](../crates/eq-client-agent/src/evidence.rs).

Every tick, Rust validates and dispatches `AgentIntent` (`locomotion`, structured `CombatIntent`, `social`) in this deterministic order:

1. **Explicit `AttackOff` (`combat.auto_attack == Some(false)`):**
   - **Always passes the target-mutation barrier** and executes immediately, even on a tick that also changes targets or requests `Sit`.
2. **Posture check (`combat.posture`):**
   - If `SetPosture(Sit)` is requested alongside `AttackOn`, `UseAbility`, or non-`Idle` locomotion: reject `AttackOn` / `UseAbility` with `PostureConflict` and override locomotion to `Idle` (if `auto_attack_on` remains true without `AttackOff`, or any actor has `is_hitting_me`, reject `Sit` with `InCombat`).
   - If `SetPosture(Stand)` is requested while sitting, submit `Stand` first; `AttackOn` / `UseAbility` in the same tick are rejected with `NotStanding` until standing posture confirms.
3. **Target-mutation barrier & automatic `attack_off` safety (`combat.target`):**
   - **Auto-attack safety on target change:** In `eq-client`, a target's death stops auto-attack, **but a plain target switch does not**. Therefore, whenever `combat.target` requests `Clear`, `Assist`, or `Select { spawn_id, revision }` while `auto_attack_on == true`:
     - **Rust automatically sends `attack_off` first** before changing target, **unless** it is `Select { spawn_id, revision }` where that exact `(spawn_id, revision)` is already known in `ClientWorld` and `attackable == true`.
     - For `Assist` (whose server-returned target is unknown until the reply arrives—it could be a merchant, friendly player, or corpse) and `Clear`, Rust **always** sends `attack_off` first if `auto_attack_on == true`.
   - **Concrete example — policy requests `Assist(tank) + AttackOn + UseAbility(Kick)` in one tick:**
     1. If `auto_attack_on == true`, Rust sends `attack_off` first so the character cannot swing at an unintended assisted target.
     2. Rust validates `(member_spawn_id, member_revision)` against the live group roster and sends `/assist`.
     3. `SetAutoAttack(true)` and `UseAbility(Kick)` are **rejected locally for this tick** with `RejectionReason::TargetPendingConfirmation`—they **never** fire on `OldMob` and **never** queue silently behind `/assist`.
     4. Any `StickTarget` targeting `OldMob` clears to `Idle` until the new target confirms.
     5. On tick `t+1` or `t+2`, once `ClientWorld` confirms the assisted target (`(spawn_id, revision)`, `attackable`, `in_melee_range`), the policy issues `AttackOn` + `Kick` safely against the verified target.
   - `TargetAction::Select` and `TargetAction::Clear` impose the same barrier on `AttackOn` and offensive `UseAbility` in the same tick (`AttackOff` still always passes).
4. **Confirmed-target combat actions (when no target mutation occurred this tick):**
   - Validate current target `(spawn_id, revision)` matches `ClientWorld`, target is living, and `attackable == true` (for `AttackOn` and offensive abilities).
   - `SetAutoAttack(true)` executes first (explicit non-toggling; no-op if already on).
   - `UseAbility(ability)` validates `has_skill`, `ready` (shared `Recovery::Strike` timers + prerequisites: bandage & stationary for `BindWound`, shield or large-race Slam for `Bash`), `!stunned`, `posture == Standing`, and `in_melee_range` (via `eq_network_game::abilities::in_melee_range` for melee strikes).
   - `TargetAction::Consider` validates `(spawn_id, revision)` and sends `/consider` (does not act as a target-change barrier).
5. **Concurrent locomotion (`locomotion`):**
   - Executes concurrently with valid `AttackOn`, `AttackOff`, `UseAbility`, and `Consider`.
   - Actor-bound locomotion (`StickTarget`) and directives (`EngageTarget`, `AssistMember`, `FollowMember`) recheck `(spawn_id, revision)` every tick; if invalid, locomotion drops to `Idle`.
6. **Social actions (`social`):**
   - Validate `(spawn_id, revision)` or `invitation_id` and never retry automatically.

### B. Canonical `attackable`, `goal_authorized`, and Latest-Victim Aggro Rules (One Rule in One Place)
- **What the client actually knows for `attackable`:** The EQ server does **not** send a "guard" or "quest NPC" flag. Rust computes `ActorObs::attackable` strictly from known `ClientWorld` facts:
  - **Always `false`:** `ActorKind::{Player, NpcCorpse, PlayerCorpse}`, player pets (`world.pet_of` any player), merchants (identifiable by NPC class), and NPCs whose consider result is friendly (`Amiable`, `Warmly`, `Kindly`, `Ally`).
  - For other living NPCs, allow active attackers and hostile considerations. An indifferent or dubious NPC also qualifies when explicitly pinned by `EngageTarget`, confirmed as the assisted member's target, or permitted by the camp filter. Match actor revisions as well as IDs.
  - Automatically consider prospective camp targets, the explicit engagement target and the confirmed assist target when their status is unknown. Keep the exclusions above even for deliberate targets. The server provides no general guard or quest-giver flag.
- **Canonical `ActorObs::goal_authorized` (computed once in Rust)**
  - `HoldCamp` uses `attackable && (is_hitting_self_or_group || (within_camp_radius && filter.matches(actor)))`. An add attacking the party bypasses pull restrictions. Difficulty increases from gray through green, light blue, blue, white, yellow and red. Use `ConColor::at_most`. Missing or unknown values on either side of a configured comparison never pass.
  - `EngageTarget { spawn_id, revision, .. }`: `attackable && actor == (spawn_id, revision)`.
  - `AssistMember { .. }`: `attackable && (is_assisted_members_current_target || is_hitting_self_or_group)`.
  - `Idle` / `Rest` / `FollowMember` / `MoveTo`: `attackable && is_hitting_self_or_group` (self-defense only).
- **Latest-victim aggro tracking (`is_hitting_me`, `hitting_group_member`):**
  - Track **only each NPC's latest melee victim** (`last_victim_id: Option<u16>`, decaying after 5 s with no swings).
  - Whenever an NPC hits a new victim, **or when `self` lands a successful `Taunt`** (confirmed by server taunt/target switch or NPC swinging at `self`), `last_victim_id` is **immediately updated to `self`**, instantly clearing `hitting_group_member` so a single stray hit does not keep penalizing the tank for 5 seconds after a clean `Taunt`.

### C. 4-Stage Action Lifecycle & Delayed Outcome Attribution
Every discrete action is tracked with `(origin_tick_id, head)` across four explicit stages:
1. **`Requested`:** Emitted in `AgentIntent`.
2. **`Accepted` / `Rejected(RejectionReason)`:** Immediate Rust validation verdict.
3. **`Sent { command_seq }`:** Submitted to `eq-network` `Outbox` (still unconfirmed).
4. **`Confirmed(ConfirmationKind)` / `Failed(FeedbackKind)` / `TimedOut`:** Subsequent evidence observed in `ClientWorld` / `EventRing`, emitted in `AgentObservation.action_outcomes` and `TrajectoryFrame.action_outcomes` with `origin_tick_id`.

The session sends no reply to an auto-attack toggle. Both hosts read the
client's attack flag immediately before and after submitting that command.
When the flag changes to the requested value, `Confirmed(AttackChanged)`
follows `Sent` on the same tick. It confirms only the local change. Server
acceptance and hits require separate evidence. A redundant stop stays at
`Sent` without a timeout. A refused toggle produces only a rejection.

For posture, skill, assist and consideration replies without request IDs,
an overlap or timeout suspends attribution. A new request can earn a receipt
after two quiet timeout periods (at least four seconds). Late replies during
that interval restart the wait. The client cannot distinguish an even later
unnumbered reply from an identical reply to a new request. A redundant
posture press while idle opens no request. An assist timeout still requires
an explicit selection or clear before combat resumes.

An unanswered outgoing group invitation blocks another invitation to that
player only. Accepting or declining an incoming offer requires the current
invitation ID. Worker submission alone never proves membership.

---

## 6. Complete Authoritative Versioned Contract (`crates/eq-client-agent`)

### A. Wire Format, Versions & Shared Golden Fixtures
- **Versions:** `PROTOCOL_VERSION: u16 = 1`, `OBS_SCHEMA_VERSION: u16 = 1`, `.eqtraj` magic bytes `b"EQTRJ001"`. Version mismatches fail fast with a diagnostic error.
- **MessagePack encoding:**
  - **Framing:** `[u32 big-endian payload length][MessagePack bytes]`, max frame `4 MiB` (`4_194_304` bytes), `TCP_NODELAY = true`.
  - **Structs:** Named maps (`rmp_serde::to_vec_named`) with explicit snake_case keys.
  - **Enums:** `serde` default externally tagged maps for data variants (`{"Steer": {"forward": 1.0, ...}}`) and string names for unit variants (`"Idle"`, `"Kick"`, `"MainTank"`).
  - **Optionals:** Always serialized explicitly (`nil` for `None`).
- **Shared golden fixtures ([v1 examples](../crates/eq-client-agent/fixtures/v1/README.md)):** Maintained by `#1718` (single-map `.msgpack` files, a framed `.eqtraj` file and matching `.json` mirrors covering solo/group observations, concurrent `AgentIntent`, `TickBatch`/`ActionBatch`, and multi-frame `TrajectoryFrame` with `HumanTakeover` + privacy stripping). Rust tests compare structs; Python tests compare decoded values with float tolerance (`rel=1e-5`, since Python packs floats as 64-bit IEEE-754 unless told otherwise).

### B. Complete Supporting Enums & Types

```rust
use eq_network_game::{abilities::Ability, combat::ConColor};

pub const PROTOCOL_VERSION: u16 = 1;
pub const OBS_SCHEMA_VERSION: u16 = 1;
pub const MAX_NEARBY_ACTORS: usize = 24;
pub const EQTRAJ_MAGIC: [u8; 8] = *b"EQTRJ001";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostKind {
    Graphical,
    Headless,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CombatRole {
    Solo,
    MainTank,
    MeleeDps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostureKind {
    Standing,
    Sitting,
    Ducking,
    Feigned,
    Dead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostureChoice {
    Stand,
    Sit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActorKind {
    Npc,
    Player,
    NpcCorpse,
    PlayerCorpse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Hostility {
    Unknown,
    Friendly,
    Neutral,
    Hostile,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingInviteObs {
    pub invitation_id: u64,
    pub inviter: String, // stripped to "" in default .eqtraj recordings
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatChannel {
    Say,
    Group,
    Tell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedbackKind {
    TooFarAway,
    CannotSeeTarget,
    TargetDead,
    NotStanding,
    Stunned,
    AbilityNotReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfirmationKind {
    TargetChanged,
    AttackChanged,
    AbilityStarted,
    PostureChanged,
    Considered,
    SocialSubmitted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionHead {
    Locomotion,
    Target,
    AutoAttack,
    Ability,
    Posture,
    Social,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectionReason {
    StaleRevision,
    TargetNotAttackable,
    TargetPendingConfirmation,
    AbilityNotReady,
    OutOfMeleeRange,
    NotStanding,
    InCombat,
    PostureConflict,
    ControlRevoked,
    QueueFull,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionOutcomeStage {
    Rejected(RejectionReason),
    Sent { command_seq: u64 },
    Confirmed(ConfirmationKind),
    Failed(FeedbackKind),
    TimedOut,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionOutcome {
    pub origin_tick_id: u64,
    pub head: ActionHead,
    pub stage: ActionOutcomeStage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrajectorySource {
    Human,
    HumanTakeover,
    Heuristic,
    Model(String),
}
```

### C. Goal Directives (`CampFilter` + `GoalDirective`)

```rust
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampFilter {
    /// Whether neutral/indifferent NPCs may be engaged (e.g., newbie zones).
    pub allow_neutral: bool,
    /// Highest consider color allowed (e.g., Some(ConColor::White)); None = no upper con cap.
    pub max_con_color: Option<ConColor>,
    /// Optional case-insensitive NPC name allowlist (empty = all names passing other checks).
    pub allowed_names: Vec<String>,
    /// Optional case-insensitive NPC name denylist (e.g., indifferent guards / quest givers).
    pub excluded_names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum GoalDirective {
    Idle,
    HoldCamp {
        x: f32,
        y: f32,
        z: f32,
        radius: f32,
        role: CombatRole,
        filter: CampFilter,
    },
    EngageTarget {
        spawn_id: u16,
        revision: u64,
        role: CombatRole,
    },
    AssistMember {
        member_spawn_id: u16,
        member_revision: u64,
        role: CombatRole,
    },
    FollowMember {
        member_spawn_id: u16,
        member_revision: u64,
        distance: f32,
    },
    Rest {
        target_hp_pct: u8,
    },
    MoveTo {
        x: f32,
        y: f32,
        z: f32,
        stop_radius: f32,
    },
}
```

### D. Observations & Events (obs.rs)

Positions and velocities use server world axes. An actor's `pos` is the client's believed place at the tick. The client carries the latest report forward from its receipt time using the same generation rules as drawing. Distance, melee range, bearings, rear positioning, pursuit and nearby selection use this position. The velocity in units per second is the reported one. If the server reports only a forward input, it is the pace at which the client draws the actor along its heading. X increases west, Y north and Z up. Angles and clearance rays count clockwise from forward.

The shared [observation builder](../crates/eq-client-agent/src/observe.rs) reads one immutable `ClientWorld`. The host supplies measured movement, model radii and geometry for the same tick. A target-specific line of sight or path result must identify the selected spawn and its current revision. A missing observation target alone cannot confirm that the session cleared its target.

- Create [actor evidence](../crates/eq-client-agent/src/actors.rs) for each admission. Correlate consideration replies to the original spawn revision. Count attackers and potential targets across all visible actors. Fill the 24 nearby slots with attackers of self or group first, then the selected target, then other actors, with player corpses last. Break ties by 3D distance and spawn ID. Publish the retained actors in distance and ID order. The selected target also has a separate slot. Above 24 complete attackers, keep the nearest 24 and continue deciding. The headless host logs the overflow. Missing required evidence can still interrupt a decision.
- [Resources](../crates/eq-client-agent/src/resources.rs) use the host's simulation clock. A member whose name matches multiple player spawns keeps a roster row without a binding. Entry health alone cannot establish current health.
- Feed the [event ring](../crates/eq-client-agent/src/events.rs) each update and its changes in receive order. Each connection owns a ring. It applies the client's language rules to incoming say, tell and group text. The first 256 events fit. Overflow invalidates the entire interval and reports the number missed.
- Withhold decisions on `ObservationGap`. A successful snapshot consumes its events and settled outcomes once. A death snapshot ends a recording interval and permits no gameplay action.

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentObservation {
    pub schema_version: u16,
    pub tick_ms: u64,
    pub admission_id: u64,
    pub zone: String,
    pub goal: GoalDirective,
    /// True whenever the active goal has an eligible living target left to kill (used for reward time-cost).
    pub goal_has_live_target: bool,

    pub self_state: SelfObs,
    pub target: Option<ActorObs>,
    pub nearby: Vec<ActorObs>,       // up to MAX_NEARBY_ACTORS, sorted by 3D distance
    pub group: Vec<GroupMemberObs>,  // leader first, then in-zone by spawn_id asc, then out-of-zone by roster_index asc
    pub pending_invite: Option<PendingInviteObs>,
    pub nav_hint: NavHintObs,
    pub events: Vec<AgentEvent>,
    pub action_outcomes: Vec<ActionOutcome>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelfObs {
    pub spawn_id: u16,
    pub level: u8,
    pub class_id: u8,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading: f32,                // EQ heading [0, 512); debug/Tier 2 only (excluded from Tier 1 neural input)
    pub posture: PostureKind,
    pub stunned: bool,
    pub unconscious: bool,
    pub stuck: bool,
    pub hp_pct: u8,
    pub hp_cur: Option<i64>,
    pub hp_max: Option<i64>,
    pub endurance_pct: Option<u8>,
    pub auto_attack_on: bool,
    pub abilities: Vec<AbilityState>, // 12 canonical Phase 1 melee Ability variants
    pub buff_ids: Vec<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbilityState {
    pub ability: Ability,
    pub has_skill: bool,
    pub ready: bool,                 // reflects shared Recovery::Strike and prerequisites
    pub remaining_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActorObs {
    pub spawn_id: u16,
    pub revision: u64,
    pub kind: ActorKind,
    pub name: String,                // stripped to "" in default .eqtraj recordings
    pub level: Option<u8>,
    pub con_known: bool,
    pub con_color: Option<ConColor>,
    pub hostility: Hostility,
    pub attackable: bool,            // canonical Rust verdict from known class/pet/consider/goal rules
    pub goal_authorized: bool,       // canonical Rust verdict from active GoalDirective + CampFilter
    pub hp_pct: Option<u8>,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading: f32,
    pub body_radius: f32,
    pub in_melee_range: bool,        // from eq_network_game::abilities::in_melee_range
    pub melee_reach: f32,            // from eq_network_game::abilities::melee_reach
    pub distance: f32,
    pub rel_bearing: f32,           // radians [-pi, pi], positive right from self toward actor
    pub target_facing_rel: f32,     // radians [-pi, pi], positive right from actor toward self
    pub posture: PostureKind,
    pub is_group_member: bool,
    /// True iff this actor's latest melee victim (within 5 s, cleared immediately on Taunt/victim switch) is self.
    pub is_hitting_me: bool,
    /// Some(member_spawn_id) iff this actor's latest melee victim is another group member.
    pub hitting_group_member: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupMemberObs {
    pub roster_index: u8,
    pub name: String,                // stripped to "" in default .eqtraj recordings
    pub spawn_id: Option<u16>,
    pub revision: Option<u64>,
    pub class_id: Option<u8>,
    pub hp_pct: Option<u8>,
    pub pos: Option<[f32; 3]>,
    pub distance: Option<f32>,
    pub is_leader: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NavHintObs {
    pub navmesh_ready: bool,
    pub target_reachable: Option<bool>,
    pub target_los: Option<bool>,
    pub clearance_rays: [f32; 8],    // clockwise from forward in 45° steps, capped at 50
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AgentEvent {
    CombatHit {
        attacker_id: Option<u16>,
        defender_id: Option<u16>,
        damage: i32,
        is_melee: bool,
        // True only for a shield return. Omitted when false in v1 maps.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_damage_shield: bool,
    },
    ActionFeedback(FeedbackKind),
    ActorDied { spawn_id: u16, was_target: bool },
    SelfDied,
    SelfRespawned { zone: String },
    ZoneChanged { zone: String, admission_id: u64 },
    Chat { channel: ChatChannel, sender: String, text: String }, // dropped in default .eqtraj recordings
}
```

### E. Structured Concurrent Actions & Turn/Steer Units (`action.rs`)

```rust
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentIntent {
    pub locomotion: LocomotionIntent,
    pub combat: CombatIntent,
    pub social: Vec<SocialAction>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CombatIntent {
    pub target: Option<TargetAction>,
    pub auto_attack: Option<bool>,   // Some(true) = AttackOn, Some(false) = AttackOff
    pub ability: Option<Ability>,
    pub posture: Option<PostureChoice>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetAction {
    Select { spawn_id: u16, revision: u64 },
    Clear,
    Assist { member_spawn_id: u16, member_revision: u64 },
    Consider { spawn_id: u16, revision: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CombatOverflowAction {
    Target(TargetAction),
    AutoAttack(bool),
    Ability(Ability),
    Posture(PostureChoice),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SocialAction {
    GroupInvite { spawn_id: u16, revision: u64 },
    GroupAccept { invitation_id: u64 },
    GroupDecline { invitation_id: u64 },
    GroupDisband,
    /// Dropped/stripped in default .eqtraj recordings unless --record-debug-text is enabled.
    Chat { channel: ChatChannel, target: Option<String>, text: String },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum LocomotionIntent {
    #[default]
    Idle,
    /// Direct continuous steering clamped to [-1.0, 1.0]^3 (Model mode 1).
    /// `turn = 1.0` equals `eq_client_movement::TURN_RATE` = 240.0 EQ heading units/sec
    /// (168.75 deg/sec, positive = clockwise/right, negative = counter-clockwise/left).
    Steer { forward: f32, strafe: f32, turn: f32 },
    /// Chase / maintain melee arc via shared extracted pursuit logic (Model mode 2).
    StickTarget {
        spawn_id: u16,
        revision: u64,
        desired_range: f32,
        behind: bool,
    },
    /// Follow a navmesh path via shared extracted route walker (Model mode 3).
    NavigateTo { x: f32, y: f32, z: f32, stop_radius: f32 },
    /// Runtime/heuristic-only helper; mapped to Steer via `applied_steer` in trajectories.
    FaceHeading(f32),
}
```

- **Turn direction and mouse steering.** EQ headings increase to the left. Positive policy turns steer right. Wrap each substep's `end_heading - start_heading` into `[-256, 256)`, negate it and sum over the interval. Divide by `eq_client_movement::TURN_RATE * elapsed_seconds` and clamp to `[-1, 1]`. At 240 heading units per second, a turn from 10 to 500 over 100 ms records as `+22/24`. Both relative bearings are right-positive, measured from the observing actor's forward direction.
- **Exact `applied_steer` definition:** **Time-weighted mean** of `(forward, strafe, turn)` actually executed by `eq-client-movement` across all sub-steps within `[t, t+1)` (2 sub-steps at 20 Hz in headless; all rendered frames during the 100 ms interval in graphical `eq-client`).

### F. Batched IPC Envelope (ipc.rs)

Choose a fresh session ID for each new session, including after process restarts, so independent recordings cannot share an episode key.

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentStepInput {
    pub agent_id: u32,
    pub session_id: u64,
    pub control_epoch: u64,
    pub episode_id: u64,
    pub tick_id: u64,
    pub episode_reset: bool,
    pub recurrent_reset: bool,
    /// True on step t if step t-1 missed its 80 ms deadline and used fallback.
    /// IMPORTANT: PPO must mask out transition (t-1), NOT step t.
    pub prev_tick_fallback: bool,
    pub obs: AgentObservation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TickBatch {
    pub protocol_version: u16,
    pub schema_version: u16,
    pub batch_tick_id: u64,
    pub steps: Vec<AgentStepInput>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentActionReply {
    pub agent_id: u32,
    pub session_id: u64,
    pub control_epoch: u64,
    pub tick_id: u64,
    pub policy_version: u64, // echoed by Python Actor for rollout staleness checks
    pub intent: AgentIntent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionBatch {
    pub protocol_version: u16,
    pub schema_version: u16,
    pub batch_tick_id: u64,
    pub actions: Vec<AgentActionReply>,
}
```

---

## 7. Simulation Independence, Deadlines, Disconnects & Reconnection

Simulation and networking **never block on inference**:

The shared Rust library provides [a nonblocking loopback transport](../crates/eq-client-agent/src/ipc.rs), [one connection per batch producer](../crates/eq-client-agent/src/link.rs) and [a decision tracker per agent](../crates/eq-client-agent/src/decision.rs). Process manual input before polling. Pass only replies matched to the latest batch to the tracker and check movement expiry every simulation frame. If a partial write blocks a new batch, report each unsent step with `send_failed` so its reset flags carry forward. Each host still owns gameplay validation and dispatch.


- **Host simulation cadences:**
  - **Headless (`apps/ma-headless`):** Runs a **20 Hz (50 ms) simulation & network loop** driving `eq-network`, `ClientWorld`, and `eq-client-movement` using each agent's current `LocomotionIntent`.
  - **Graphical (`eq-client`):** Continues moving the character **every rendered frame** via its ordinary Bevy frame loop and latches a new `AgentIntent` at the 10 Hz policy beat (checking the independent 300 ms movement expiry timer each frame).
- **10 Hz (100 ms) async IPC loop (both hosts):** Runs on a background I/O thread / non-blocking socket. Sends `TickBatch` every 100 ms without ever blocking movement or networking.
- **Strict reply validation:** Apply an `AgentActionReply` **only if all four match** and it has not already been consumed:
  1. `reply.session_id == agent.session_id`
  2. `reply.control_epoch == agent.control_epoch`
  3. `reply.tick_id == agent.latest_sent_tick_id` (not stale, duplicate, or out-of-order)
  4. Arrived within the **80 ms soft deadline** of `tick_sent_at`
- **Terminal `SelfDied` row:** When a character dies, the host sends one final `AgentStepInput` whose `obs.events` contains `AgentEvent::SelfDied` to close the last transition for the learner; the server emits no `AgentActionReply` and takes no action for that row while answering every other row in the same `TickBatch` normally.
- **Independent 300 ms movement expiry:** Both hosts track `last_valid_locomotion_at: Instant` independently of socket timeouts. If **300 ms** elapse without a valid accepted movement decision, locomotion transitions unconditionally to `LocomotionIntent::Idle`.
- **Missed deadlines:** Mark `fallback_tick = true` on the missed tick `t-1`'s `TrajectoryFrame` and set `prev_tick_fallback = true` on step `t`'s `AgentStepInput` (telling online PPO to mask out transition `t-1`). **Never replay discrete `CombatIntent` or `SocialAction` commands.**
- **IPC disconnect & reconnect:** On socket close or 2,000 ms without any valid `ActionBatch`: enter `Idle` within `<=300 ms` of last valid locomotion, clear queued discrete commands, increment `control_epoch`, keep EQ sessions alive (optional `--disconnect-camp-secs`, off by default in local eval arenas), reconnect with exponential backoff, and on reconnect bump `episode_id` and `control_epoch` with `episode_reset = true` and `recurrent_reset = true` (never replaying pre-disconnect commands).

---

## 8. `.eqtraj` File Format, Causal Pairing & Recurrent-State Lifecycle (`record.rs`)

### `.eqtraj` File Layout

The [writer's close report](agent-runtime.md#read-the-recording) is a separate
JSON file. It does not change the v1 header, frames or fixtures.

Every `.eqtraj` file consists of:
1. **Fixed 8-byte magic header:** `b"EQTRJ001"`
2. **Length-prefixed MessagePack `TrajectoryFileHeader`:**
   ```rust
   #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
   pub struct TrajectoryFileHeader {
       pub schema_version: u16,
       pub created_unix_ms: u64,
       pub zstd_compressed: bool,   // if true, remaining stream is zstd-compressed length-prefixed frames; flush zstd every few seconds (~50 frames) so crash-truncated files preserve completed frames
       pub debug_text_included: bool,
       pub host_kind: HostKind,
   }
   ```
3. **Sequential length-prefixed MessagePack `TrajectoryFrame` records:**
   ```rust
   #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
   pub struct TrajectoryFrame {
       pub schema_version: u16,
       pub agent_id: u32,
       pub session_id: u64,
       pub control_epoch: u64,
       pub episode_id: u64,
       pub tick_id: u64,
       pub episode_reset: bool,
       pub recurrent_reset: bool,
       pub fallback_tick: bool,
       pub source: TrajectorySource,
       pub obs: AgentObservation,     // captured at tick t
       pub intent: AgentIntent,       // canonical single-choice-per-head actions in [t, t+1) for obs_t
       pub extra_human_actions: Vec<CombatOverflowAction>,
       pub applied_steer: [f32; 3],   // time-weighted mean (forward, strafe, turn) in [t, t+1)
       pub action_outcomes: Vec<ActionOutcome>,
   }
   ```

### Causal Pairing & Multi-Action Human Reduction
- Always pair `obs_t` (captured at tick `t`) with `intent` and `applied_steer` emitted/executed during `[t, t+1)`, flushing the completed frame at `t+1`. Never pair `obs_{t+1}` with actions from `[t, t+1)`.
- When a human triggers >1 action in the same `CombatIntent` field within 100 ms: keep last `target`, final `auto_attack`/`posture`, and first accepted `ability` in `intent.combat`, recording earlier/extra presses in `extra_human_actions`.

### Episode & Recurrent-State Lifecycle Table

The [controller](../crates/eq-client-agent/src/controller.rs) starts paused. The host validates [launch options](../crates/eq-client-agent/src/options.rs) against the final private EQEmu configuration before connecting. Named assist and follow goals suspend when the live roster no longer resolves a unique member. The [timeline](../crates/eq-client-agent/src/timeline.rs) closes each interval before taking the next decision and keeps [manual input](../crates/eq-client-agent/src/manual.rs) separate from policy requests.

After applying a death update, close the open interval and take the terminal observation before the next update. If a model transition needs closing, send its `SelfDied` row once. The [policy link](../crates/eq-client-agent/src/link.rs) expects no reply for that row and continues timing any live peers. Missing geometry produces an observation gap. The next admission retains the respawn marker.

| Transition | `episode_id` | `episode_reset` | `recurrent_reset` | `control_epoch` | Notes |
| --- | --- | --- | --- | --- | --- |
| Initial world admission | `+1` | `true` | `true` | `+1` | Starts clean episode |
| `SelfDied` -> `SelfRespawned` | `+1` on respawn | `true` on respawn | `true` on respawn | **`+1` on respawn** | Death tick is true RL terminal (`V_next = 0`); respawn bumps `control_epoch` to drop any pre-death reply |
| `ZoneChanged` | `+1` | `true` | `true` | `+1` | RL truncation (bootstrap `V`); clears hidden state |
| Bound goal member lost or replaced, or observation gap | `+1` | `true` | `true` | `+1` | RL truncation across missing decisions |
| EQ or IPC disconnect -> reconnect | `+1` | `true` | `true` | `+1` | RL truncation; drops stale replies; never replays actions |
| Manual **Takeover** (`HumanTakeover`) | Unchanged | `false` | `false` | `+1` | Keeps combat context for DAgger; drops late IPC replies |
| Explicit **Handback** | Unchanged | `false` | `true` | `+1` | Resumes from fresh observation with clean GRU hidden state |

---

## 9. Phase 1 Measurable Acceptance Criteria (Local EQEmu or Human-Approved Servers)

Phase 1 is complete when **all 7 milestones** pass on a local private EQEmu server, or on Project 1999, TAKP, Quarm, or a public EQEmu server with explicit human approval at all times:

1. **Prerequisites, movement extraction & shared core:** Prerequisite `eq-network` PR (`Deserialize` on `Ability`/`ConColor` + `melee_reach`) is merged and repinned; route walking & pursuit (~2,842 lines across renderer and old headless motion) are extracted across incremental PRs; `crates/eq-client-agent` (including `GoalSource`, `CampFilter`, canonical `attackable`/`goal_authorized`, latest-victim aggro, auto-`attack_off` on unsafe target change, privacy stripping test, and `fixtures/v1/` golden fixtures) passes Rust and Python tests; both hosts enforce explicit per-run human approval naming any server outside the local network (never from saved settings, environment variables, or `--policy-autostart`), with an automated test verifying the refusal when approval is absent.
2. **Graphical agent execution, immediate takeover & explicit handback:** Run `HeuristicMeleePolicy` and an IPC-served policy in graphical `eq-client` with the HUD goal selector; demonstrate immediate manual takeover during active combat (including with an in-flight IPC request—verifying immediate halt, queued-command cancellation, late-reply rejection, and `HumanTakeover` recording) and explicit handback from a fresh observation with `recurrent_reset = true`.
3. **Mixed-host coordinated group (1 graphical + 2 headless):** Run one watched character in graphical `eq-client` alongside two `ma-headless` party members as a coordinated `MainTank` + 2 `MeleeDps` group using identical gameplay mechanics.
4. **6 concurrent headless agents sharing zone resources:** Run 6 simultaneous `ma-headless` characters in one process in a real EQ zone containing water and doors, sharing a single `Arc<ZoneAssets>`, with concurrent movement + auto-attack + melee abilities and zero "refused attack while moving" errors.
5. **30 minutes unattended solo & sustained group combat:** Demonstrate 30 minutes of unattended solo melee (`HoldCamp` <-> `Rest` via `GoalSource`) and sustained 3-character group combat covering positioning, chasing fleeing mobs, adds, `/assist`, tank aggro recovery (`Taunt`), melee abilities (`Recovery::Strike` respected), `Rest` sitting recovery, and death/respawn recovery.
6. **Python trajectory loading verified:** Load human, `HumanTakeover`, and heuristic `.eqtraj` recordings in Python; verify `EQTRJ001` header, causal `obs_t` -> `[t, t+1)` pairing, `episode_id` / `episode_reset` / `recurrent_reset` / `fallback_tick` boundaries, zero leaked player names or chat text in default files, `applied_steer`, `CombatIntent` labels, and `action_outcomes`.
7. **Batched IPC, fault-injection & cleanup PR landed:**
   - Exercise batched IPC across 6 concurrent agents under normal load (reporting separate serialization, loopback, inference, and end-to-end latency percentiles) AND under fault injection (>80 ms / >300 ms latency, disconnects/reconnects, stale/duplicate/out-of-order/previous-session/pre-takeover replies).
   - Land the consolidated cleanup PR retiring `apps/ma-agent`, agent-only files in `eq-client-script/src/control/`, `eq-client-render/src/script/control/{agent,battle,observe}.rs` (after moving takeover input detection), `online.rs` agent event-journal hooks, old doc sections, and obsolete MCP CI checks—while keeping `--script-control`, `eqscript`, and ordinary UI/script tests green.

---

## 10. Proposed Later Milestones: Interruptible Routines and Rule-Based Looting

**Status:** Proposal only, not implemented. Milestones 2 and 3 here are later program milestones, distinct from the seven numbered Phase 1 acceptance milestones in Section 9. Timing and order are not decided yet. This section adds no schema or `v1` fixture changes and leaves the Phase 1 melee scope untouched.

### A. Fixed interruptible routines in Rust (proposed Milestone 3)

Multi-step window procedures—bank, merchant purchases and sales, player-to-player trade, and NPC dialogue or multi-slot quest turn-ins—are fixed routines in Rust, not learned actions. Neither the fast tactical model nor the slower planner clicks through windows. The planner chooses the goal, and a fixed Rust routine carries it out. The routine stops immediately when the character is attacked, using the same condition as breaking `Rest` in `GoalSource` (`is_hitting_me`). After the interruption, the fast tactical model keeps the character safe and resumes fighting; the routine does not click through combat.

### B. Rule-based corpse looting (proposed Milestone 2)

Looting is a rule in `GoalSource` beside `Rest`, not a learned action and not a new model head. When the active goal has no live target and a lootable corpse lies in the camp, `GoalSource` starts looting. A fixed routine walks to the corpse, opens it, takes items by rule, and closes it. The routine stops at once when anything hits the character, leaving safety to the fast tactical model. If the model needs to know why the character is walking to a corpse, the observation's `goal` field can carry that reason; however, `GoalDirective` has no loot value yet. Adding one changes the format, so it belongs in `v2`. No new action label is required.
