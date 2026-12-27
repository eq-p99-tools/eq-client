# Agent Control Architecture Spec (Living-Server Hybrid Agents)

[Documentation index](README.md) · [Architecture](../ARCHITECTURE.md) · [Agent training spec](agent-training-spec.md)

> **Target Vision:** A living private EQEmu server populated by many concurrent AI agents that behave like real players—claiming camps, fighting solo and in groups, farming items, zoning, and socializing—driven by a **two-tier hybrid AI stack** (a small, fast locally trained tactical model + a slower strategic/social planner).
>
> **Core Phase 1 Requirement:** Watch one character play in the **graphical client** alongside **headless party members**, take over immediately with manual input, and explicitly hand control back—with both hosts sharing the same gameplay mechanics, `HeuristicMeleePolicy`, trained IPC policies, and causal `.eqtraj` recording.
>
> **Phase 1 Scope:** Solo and group **melee combat** (`Solo`, `MainTank`, `MeleeDps`: engage, position/face/chase, auto-attack, melee abilities, `/consider`, `/assist`, adds/fleeing, sit/stand regen, death/respawn recovery) on **private local EQEmu only**, plus graphical takeover/handback (`HumanTakeover` DAgger capture), multi-session headless execution, and async batched IPC.
> **Deferred to Phase 2+:** `Puller` role, looting, trading, spellcasting, and the Tier 2 strategic/social LLM planner.
>
> **Compatibility Policy:** `v0.2.0-rc.2` is cut and contains an early, off-by-default preview of agent control, but **we require no backwards compatibility for that preview surface**—scrap and replace it cleanly rather than keeping deprecation shims.

---

## 1. Executive Summary & Team Ownership

The repository already has strong foundations for authentic agent play:
- Real Titanium/EQEmu wire fidelity (`eq-network`) and canonical melee rules (`eq_network_game::abilities::Ability`, `Recovery`, and `in_melee_range`).
- Engine-free world state (`eq-client-core`) and player movement simulation (`eq-client-movement`).
- Engine-free zone collision and navigation meshes (`CollisionWorld` and `navmesh::SizedMeshes` in `eq-client-core::movement`).
- Explicit, non-toggling command semantics (`attack_on` / `attack_off`, revision-pinned spawn identities, and `ClientWorld`/`Outbox` request tracking).

However, **the current agent control stack ([`apps/ma-agent`](../apps/ma-agent/README.md), [`apps/ma-headless`](../apps/ma-headless/README.md)'s file protocol, and the agent-only parts of [`crates/eq-client-script/src/control/`](../crates/eq-client-script/src/control.rs)) is pointed at the wrong architecture**:
- It is built as a **slow, sequential, file-polled MCP harness** (`status.json` / `request.json`) for one untrusted LLM issuing one blocking action at a time.
- It invests heavily in **stationary `Resident` profiles (`scout`/`companion`/`homebody`), daily-quota `Population` checkpointing (`3–12` turns/day), and `ma-evaluate`**—none of which scale to real-time combat, learned models, or dozens of living-server residents.
- `ma-headless` currently disables movement on zones with water or doors, refuses `attack_on` while moving, duplicates zone data per OS process, and exits on zone transfers.

### Implementation Ownership & Authoritative Schema

| Team | Owns |
| --- | --- |
| **Rust Runtime Team (`#1718`)** | `crates/eq-client-agent` (authoritative Rust schema & **golden fixtures** in `crates/eq-client-agent/fixtures/v1/`), engine-free movement/pursuit extraction, shared gameplay validation & outcome tracking, multi-session `apps/ma-headless`, graphical `eq-client` agent execution (`--policy`, takeover/handback, `--record-trajectories`), `HeuristicMeleePolicy`, async IPC client, and final cleanup PR retiring obsolete agent code. |
| **ML / Training Team (`#1719`)** | `tools/agent-trainer/`, Python compatibility tests against `crates/eq-client-agent/fixtures/v1/`, egocentric tensor featurization, Entity-Attention + GRU model, Stage 1 BC / Stage 2 DAgger / Stage 3 async PPO trainers, `serve.py` inference server, multi-run local arena evaluator, and ONNX export. |

Because both teams test against the same versioned golden fixtures in `crates/eq-client-agent/fixtures/v1/`, both can implement in parallel before either side is complete.

---

## 2. Keep, Carry Over, Scrap, and In-Flight PR Dispositions

### Keep Intact (Do Not Break)
- **Ordinary player scripting (`eqscript`) and `--script-control`:** Testers and nightly runs depend on `--script-control` (`start`, `stop`, `status`, `runbook_start`, `runbook_result`, `runbook_export`) and ordinary UI/script regression tests. Keep `eqscript` completely independent of the new agent runtime. **Explicitly keep:**
  - `crates/eq-client-script/src/control/files.rs`
  - `crates/eq-client-script/src/control/runbook.rs`
  - `crates/eq-client-script/src/control/protocol.rs` (for `start`, `stop`, `status`, and `runbook_*`)
  - The graphical `--script-control` execution/runbook harness and ordinary scripting/UI regression tests currently bundled with agent test suites.
- **`eq-network` + `eq-client-core` + `eq-client-movement`:** Real protocol, world reduction, collision/navmesh, explicit non-toggling commands, and `ClientWorld`/`Outbox` request tracking ("sent ≠ accepted").
- **Human input detection in graphical `eq-client` (`player_input_revision`, `player_active`):** Core mechanism for Phase 1 immediate takeover and `HumanTakeover` DAgger capture.

### Carry Over From Merged Agent Work (Before Removal)
Keep the currently merged agent code on `main` until the new runtime is ready, then remove the obsolete scaffolding together in one cleanup PR. Review and carry forward both gameplay logic and relevant regression tests from merged PRs (`#1701`, `#1710`, `#1711`, and the existing graphical/headless stacks):
- **Actor identity & invitation-ID validation (`#1701`):** Revision-pinned `(spawn_id, revision)` and `invitation_id` checks at dispatch.
- **Ordered gameplay events & resource observation (`#1711`):** Carry forward the ordered change capture from `crates/eq-client-script/src/control/events.rs` and `observe/perception.rs` into `eq-client-agent`.
- **Distance-ordered nearby actor filtering & visibility checks (`#1710`):** Flat top-24 list (dropping pagination).
- **Existing movement, approach, combat, group evidence, ability checks, action outcomes, headless session wiring, and background zone loading** (and their regression tests, separated cleanly from obsolete MCP tests).

### Scrap in One Cleanup PR (Once Replaced)
Remove only the obsolete agent-control scaffolding (leaving `--script-control`, `eqscript`, and ordinary UI/script tests green):
- **`apps/ma-agent` in full:** MCP stdio server (`mcp.rs`, `control.rs`, `exchange.rs`), stationary `Resident` policies (`policy.rs`), daily-quota `Population` scheduler (`policy/population.rs`, `residents.rs`), `ma-evaluate`, `COVERAGE.md`, and `PERSONALITIES.md`.
- **Agent-only parts of `crates/eq-client-script/src/control/`:** `action.rs`, `observe.rs`, `packs.rs`, `party.rs`, `play.rs`, `events.rs` (after porting to `eq-client-agent`), `nearby_cases.rs`, the `act` and `enter_world` operations in `protocol.rs`, `EQ_AGENT_CONTROL`, and `crates/eq-client-script/tests/control_inventory.rs`.
- **Obsolete CI checks in [`.github/workflows/lint.yml`](../.github/workflows/lint.yml):** Remove the `control_inventory` and `mcp::tests::coverage` test steps in the same cleanup PR.
- **Single-admission/file-bridge guards in `apps/ma-headless`:** The 4 Hz `status.json`/`request.json` file exchange, the blanket movement ban on zones with water/doors, refusing `attack_on` during movement, and terminating on zone transfer.

### Dispositions for Open PRs on Hold

| PR | Decision | Rationale |
| --- | --- | --- |
| `eq-client` `#1713` (*Approach a selected actor and cast observed spells without a window*) | **Close** | Mostly `ma-agent` / `COVERAGE.md` / file-bridge plumbing and spellcasting (deferred to Phase 2+). Target pursuit (`StickTarget`) will be built cleanly from the shared engine-free movement extraction (Section 3B). |
| `eq-client` `#1717` (*Keep group changes, assist and chat tied to the observed character*) | **Close** | Heavily coupled to the scrapped MCP/file-control/script-control layer. Implement `CombatIntent` `/assist` directly in `eq-client-agent` and shared host dispatch instead. |
| `eq-network` `#708` (*Recheck the selected meal or merchant item before sending it*) | **Keep open / merge independently** | Pure `eq-network` safety improvement for human play and future Phase 2+ economy agents, with zero coupling to `ma-agent`. Not required for Phase 1 melee. |
| `eq-network` `#709` (*Check both sides of a trade before accepting it*) | **Keep open / merge independently** | Pure `eq-network` trade safety improvement for human play and future Phase 2+ agents, with zero coupling to `ma-agent`. Not required for Phase 1 melee. |

---

## 3. Private-Server Lock, Movement Extraction & Graphical Takeover

### A. Private-Server Lock & Recording Privacy (Replacing `EQ_AGENT_CONTROL`)
Removing `EQ_AGENT_CONTROL` must **not** weaken server-safety or privacy boundaries:
- **Hard local-EQEmu enforcement (both hosts):**
  - `apps/ma-headless` connects **only** to `ServerProtocol::EqEmu` at **local addresses only** (loopback `127.0.0.1` / `::1` or explicit private-local endpoint check in `eq-network`). It refuses Project 1999, TAKP, Quarm, and any public address.
  - Graphical `eq-client --policy ...` and `--record-trajectories ...` enforce the **same local private EQEmu restriction** and refuse to arm or record on any public server.
- **Default PII stripping in `.eqtraj`:** Even on a private server, `.eqtraj` recordings strip `ActorObs::name`, `GroupMemberObs::name`, and `AgentEvent::Chat` by default (writing empty strings / dropping `Chat` events) because Tier 1 never reads strings. Only an explicit local-only flag (`--record-debug-text`) may retain them, and `.eqtraj` files stay gitignored.

### B. Dedicated Prerequisite: Extract Route Walking & Target Pursuit Out of `eq-client-render`
While `CollisionWorld` and `navmesh::SizedMeshes` are already engine-free in `eq-client-core::movement`, **the high-level route walker and target-chasing/approach code still lives inside `eq-client-render`** (~1,100+ lines across `crates/eq-client-render/src/script/walking.rs`, `continuing/walk.rs`, and `guiding.rs`).

Plan this extraction as **Step 1 before building `StickTarget` and `NavigateTo` in both hosts**:
1. Move waypoint-following, navmesh path replanning, stuck detection, and target pursuit steering into `eq-client-movement` (or `eq-client-core::movement`) as pure engine-free logic over `CollisionWorld`, `SizedMeshes`, and `ClientWorld`.
2. Route graphical `eqscript` walking, graphical agent control, and headless agent control through that **one shared implementation** so graphical and headless party members obey identical movement physics.

### C. Graphical Client Agent Execution, Immediate Takeover & Explicit Handback (Phase 1)
Watching one character play in graphical `eq-client` alongside headless party members is a **first-class Phase 1 requirement**:

1. **Startup & Arming:**
   - Launch graphical `eq-client` with `--policy heuristic` or `--policy ipc://127.0.0.1:PORT` (plus optional `--record-trajectories <path>`), gated strictly to local private EQEmu.
   - Upon world admission, the agent starts **disarmed (`Paused`)** by default (with an explicit HUD status indicator + toggle/hotkey to arm/hand back control, plus an optional `--policy-autostart` CLI flag for unattended local tests).
2. **Immediate Manual Takeover:**
   - Any genuine manual player input in `eq-client` (`player_input_revision` advance or `player_active == true`, via the existing input owner—keyboard, mouse button, or scroll wheel; mouse hover alone does not take over) **immediately** triggers takeover on that frame:
     1. **Stop movement:** Immediately set active locomotion to `LocomotionIntent::Idle` and release all agent-held movement inputs.
     2. **Cancel queued actions:** Drop any unsubmitted `CombatIntent` / `SocialAction` commands waiting in the local agent queue.
     3. **Invalidate pending inference replies:** Increment the monotonic **`control_epoch: u64`**. Any in-flight IPC `ActionBatch` reply arriving afterward carries the old `control_epoch` and is **discarded silently**—it can never move or trigger combat after takeover.
     4. **In-flight server commands:** Commands already handed to `eq-network` cannot be retracted; the runtime records their real status honestly (`Sent`, waiting for `ClientWorld` settlement), never fabricates cancellation, and never retries them.
     5. **DAgger recording switch:** Immediately switch trajectory frame labeling from `Model(...)` / `Heuristic` to **`TrajectorySource::HumanTakeover`** (preserving the current `episode_id` so the combat context before takeover stays intact for DAgger training).
3. **Explicit Handback:**
   - Control **never** returns to the agent automatically when keys are released or after an idle timer.
   - The player explicitly triggers **Handback** via the HUD button or dedicated hotkey.
   - On handback:
     1. Require a **fresh post-handback `AgentObservation`** captured after the last manual input frame.
     2. Increment `control_epoch` again and set **`recurrent_reset = true`** on the first post-handback `AgentStepInput` (so the GRU hidden state resets cleanly rather than carrying stale pre-takeover memory, while `episode_id` stays continuous across the fight).
     3. Resume dispatching `TickBatch` (or `HeuristicMeleePolicy`) from that fresh observation and switch recording source back to `Model(...)` / `Heuristic`.
4. **Takeover/Handback During Active Combat With Pending IPC:**
   - Walk-through: At `t = 100`, graphical `eq-client` sends `TickBatch(tick_id=42, control_epoch=3)` during melee combat. At `t = 135`, the player presses `S` + `Taunt` (`player_input_revision` advances). Immediately at `t = 135`: `control_epoch` becomes `4`, agent steering halts, queued agent commands clear, player's `S` + `Taunt` execute natively and record as `HumanTakeover`. At `t = 155`, `ActionBatch(tick_id=42, control_epoch=3)` arrives late from Python—dropped because `3 != 4`. At `t = 400`, player clicks Handback: `control_epoch` becomes `5`, next fresh observation sends `TickBatch(tick_id=45, control_epoch=5, recurrent_reset=true)`, and the agent resumes cleanly.

---

## 4. Target Architecture & Shared Gameplay Layer

```mermaid
flowchart TB
    subgraph Server["Private Local EQEmu Server"]
        EQ["World / Zone Servers (Local Only)"]
    end

    subgraph Shared["Shared Engine-Free Core (eq-client-agent + eq-client-core + eq-client-movement)"]
        Core["AgentObservation + ActionValidation + OutcomeTracker + Causal Recorder + HeuristicMeleePolicy"]
        ZCache["Shared ZoneAssets (Arc): CollisionWorld + SizedMeshes NavMesh + Extracted Pursuit/Route"]
    end

    subgraph Hosts["Two Hosts, Identical Gameplay Rules"]
        GFX["Graphical eq-client (1 watched character)\n--policy heuristic|ipc://... + Takeover/Handback"]
        HL["Multi-Session ma-headless (N party/camp characters)\nShared Arc<ZoneAssets> per zone"]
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

Both graphical `eq-client` and multi-session `apps/ma-headless` share **the exact same `eq-client-agent` driver** (observation builder, action validator/orderer, outcome tracker, movement/pursuit executor, heuristic policy, causal recorder, and IPC client), so mixed groups (e.g., 1 graphical character + 2 headless party members) execute identical gameplay mechanics.

---

## 5. Action Ordering, Gameplay Validation & Outcome Attribution

**Core rule:** **Rust always enforces all gameplay rules at dispatch**, even when Python masks invalid actions.

### A. Channel Ordering, Dependencies & Conflict Rules (Within One Tick)
Every tick, an `AgentIntent` contains concurrent `locomotion`, structured `combat: CombatIntent` (at most one choice per orthogonal head), and `social: Vec<SocialAction>`. Rust evaluates and dispatches them in this exact deterministic order:

1. **Posture check (`combat.posture`):**
   - If `SetPosture(Sit)` is requested in the same tick as `AttackOn`, `UseAbility`, or non-`Idle` `LocomotionIntent`: **`Sit` conflicts with combat/movement**—reject `AttackOn` / `UseAbility` with `PostureConflict` and override locomotion to `Idle` (or if already taking melee hits / `auto_attack_on` without `AttackOff`, reject `Sit` with `InCombat`).
   - If `SetPosture(Stand)` is requested while sitting, submit `Stand` first; `AttackOn` / `UseAbility` in the same tick are rejected with `NotStanding` until standing posture is confirmed on the next tick.
2. **Target-mutation barrier (`combat.target`):**
   - `Target`, `TargetClear`, and `Assist` mutate target selection.
   - **Concrete example — policy requests `Assist(tank) + AttackOn + UseAbility(Kick)` in one tick:**
     - Suppose the character is currently targeting `OldMob` (or nothing) and the policy emits `CombatIntent { target: Some(Assist { member_spawn_id, member_revision }), auto_attack: Some(true), ability: Some(Ability::Kick), posture: None }`.
     - Because `/assist` is asynchronous on the server (the new target is unknown until the server replies), **`Assist` acts as a target-mutation barrier for this tick**:
       1. Rust validates `(member_spawn_id, member_revision)` against the live group roster in the current admission and sends `/assist`.
       2. `SetAutoAttack(true)` and `UseAbility(Kick)` are **rejected locally for this tick** with `RejectionReason::TargetPendingConfirmation`—they **never** execute against `OldMob` and **never** queue silently behind `/assist`.
       3. Any `StickTarget` targeting `OldMob` is cleared to `Idle` until the new target arrives.
       4. On a subsequent tick (`t+1` or `t+2`), once `ClientWorld` confirms the assisted target (with its real `(spawn_id, revision)`, `attackable`, and `in_melee_range`), the policy sees the confirmed target and issues `AttackOn` + `Kick` safely. If `/assist` fails or returns a friendly/corpse target, nothing ever fires on the wrong mob.
   - The same barrier applies to `Target { spawn_id, revision }` (target-dependent commands wait for confirmed selection) and `TargetClear`.
3. **Confirmed-target combat actions (when no target mutation occurred this tick):**
   - Validate current target's `(spawn_id, revision)` still matches `ClientWorld`, target is living and `attackable == true` (for `AttackOn` and offensive abilities).
   - `SetAutoAttack(bool)` executes first (explicit non-toggling; no-op if already in desired state).
   - `UseAbility(ability)` validates `has_skill`, `ready` (including shared `Recovery::Strike` recovery), `!stunned`, `posture == Standing`, `in_melee_range` (for melee strikes via `eq_network_game::abilities::in_melee_range`), and skill prerequisites (`BindWound` requires bandage + stationary; `Bash` requires shield or large-race Slam).
   - `Consider { spawn_id, revision }` validates `(spawn_id, revision)` and submits `/consider`.
4. **Concurrent locomotion (`locomotion`):**
   - Evaluates concurrently with valid `AttackOn`, `AttackOff`, `UseAbility`, and `Consider` (no more "refused attack while moving").
   - Actor-bound locomotion (`StickTarget { spawn_id, revision, .. }`) and `GoalDirective::FollowMember { member_spawn_id, member_revision, .. }` / `EngageTarget` recheck `(spawn_id, revision)` every tick; if the actor dies, despawns, or changes revision, locomotion drops cleanly to `Idle`.
5. **Social actions (`social`):**
   - `GroupInvite`, `GroupAccept`, `GroupDecline`, `GroupDisband`, `Chat` each validate `(spawn_id, revision)` or `invitation_id` and never retry automatically.

### B. 4-Stage Action Lifecycle & Delayed Outcome Attribution
Never conflate "policy asked" with "server confirmed". The shared runtime tracks every discrete action with `(origin_tick_id, head)` across four explicit stages:

1. **`Requested`:** Emitted by the policy or human in `AgentIntent`.
2. **`Accepted` / `Rejected(RejectionReason)`:** Immediate Rust gameplay validation verdict against `ClientWorld`.
3. **`Sent { command_seq }`:** Submitted to `eq-network` `Outbox` (still unconfirmed by the server).
4. **`Confirmed(ConfirmationKind)` / `Failed(FeedbackKind)` / `TimedOut`:** Subsequent evidence observed in `ClientWorld` / `EventRing` (e.g., target selection updated, `CombatHit` landed, `Recovery::Strike` started, posture changed, or server returned `TooFarAway` / `CannotSeeTarget` / `AbilityNotReady`, or a bounded wait window expired without confirmation).

Completed/settled outcomes are emitted in `AgentObservation.action_outcomes` and recorded on `TrajectoryFrame.action_outcomes` tagged with `origin_tick_id` so training, DAgger auditing, and reward attribution match delayed game results to the exact originating tick.

---

## 6. Authoritative Versioned Contract (`crates/eq-client-agent`)

### A. Schema Version, Wire Encoding & Shared Golden Fixtures
To prevent Rust/Python drift, lock the wire serialization rules explicitly:
- **Versions:** `PROTOCOL_VERSION: u16 = 1` (IPC envelope) and `OBS_SCHEMA_VERSION: u16 = 1` (observation/intent/trajectory schema). Both sides verify versions on handshake and every `.eqtraj` header; mismatches fail fast with a diagnostic error.
- **MessagePack format:**
  - **Framing:** `[u32 big-endian payload length][MessagePack bytes]`, max frame size `4 MiB` (`4_194_304` bytes), `TCP_NODELAY = true`.
  - **Struct encoding:** Named maps (`rmp_serde::to_vec_named`) with explicit snake_case field keys—never positional arrays.
  - **Enum encoding:** `serde` default externally tagged maps for data variants (e.g., `{"Steer": {"forward": 1.0, "strafe": 0.0, "turn": -0.2}}`) and string names for unit variants (e.g., `"Idle"`, `"Kick"`, `"MainTank"`).
  - **Optional fields:** Always serialized explicitly (`nil` for `None`, value for `Some`), never skipped via `skip_serializing_if`, so Python sees a uniform map shape.
- **Shared golden fixtures (`crates/eq-client-agent/fixtures/v1/`):**
  - Maintained by the `#1718` Rust team as committed `.msgpack` binaries paired with human-readable `.json` mirrors:
    1. `observation_solo.msgpack` & `observation_group.msgpack`
    2. `intent_concurrent.msgpack` (covering all 4 locomotion modes + all `CombatIntent` heads)
    3. `ipc_tick_batch.msgpack` & `ipc_action_batch.msgpack` (covering `session_id`, `control_epoch`, `episode_id`, `episode_reset`, `recurrent_reset`, `prev_tick_fallback`)
    4. `trajectory_human_takeover.msgpack` (multi-frame causal sequence with `applied_steer`, `action_outcomes`, and `extra_human_actions`)
  - Both Rust (`cargo test -p eq-client-agent`) and Python (`pytest tools/agent-trainer/tests/test_schema_fixtures.py`) validate exact deserialization and round-trip compatibility against these fixtures in CI.

### B. Goal Conditioning (`GoalDirective`)
Every actor-referencing directive carries `(spawn_id, revision)` (`Puller` deferred to Phase 2+):

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CombatRole {
    Solo,
    MainTank,
    MeleeDps,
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

### C. Typed Observation, Hostility & Event Ring (`obs.rs`)

```rust
use eq_network_game::abilities::Ability;

pub const PROTOCOL_VERSION: u16 = 1;
pub const OBS_SCHEMA_VERSION: u16 = 1;
pub const MAX_NEARBY_ACTORS: usize = 24;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentObservation {
    pub schema_version: u16,
    pub tick_ms: u64,
    pub admission_id: u64,
    pub zone: String,
    pub goal: GoalDirective,

    pub self_state: SelfObs,
    pub target: Option<ActorObs>,
    pub nearby: Vec<ActorObs>,      // up to MAX_NEARBY_ACTORS, sorted by 3D distance
    pub group: Vec<GroupMemberObs>, // leader first, then in-zone by spawn_id asc, then out-of-zone by roster_index asc
    pub pending_invite: Option<PendingInviteObs>,
    pub nav_hint: NavHintObs,
    pub events: Vec<AgentEvent>,    // ordered delta since previous observation
    pub action_outcomes: Vec<ActionOutcome>, // settled/rejected outcomes referencing origin_tick_id
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelfObs {
    pub spawn_id: u16,
    pub level: u8,
    pub class_id: u8,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading: f32,               // EQ heading [0, 512); debug/Tier 2 only (excluded from Tier 1 neural input)
    pub posture: PostureKind,       // Standing, Sitting, Ducking, Feigned, Dead
    pub stunned: bool,
    pub unconscious: bool,
    pub stuck: bool,
    pub hp_pct: u8,
    pub hp_cur: Option<i64>,
    pub hp_max: Option<i64>,
    pub endurance_pct: Option<u8>,
    pub auto_attack_on: bool,
    /// Built directly from eq_network_game::abilities::Ability (12 canonical Phase 1 melee abilities).
    /// `ready` incorporates shared Recovery::Strike timers and prerequisites (bandage+still for BindWound,
    /// shield or large-race Slam for Bash).
    pub abilities: Vec<AbilityState>,
    pub buff_ids: Vec<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbilityState {
    pub ability: Ability,
    pub has_skill: bool,
    pub ready: bool,
    pub remaining_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Hostility {
    Unknown,   // not yet considered and not actively attacking self/group
    Friendly,  // friendly player, player pet, merchant, guard, quest/amiable+ NPC
    Neutral,   // indifferent/dubious non-aggressive NPC (only attackable if explicitly authorized by goal)
    Hostile,   // actively hitting self/group or threatening/scowling/ready-to-attack NPC
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActorObs {
    pub spawn_id: u16,
    pub revision: u64,
    pub kind: ActorKind,            // Npc, Player, NpcCorpse, PlayerCorpse
    pub name: String,               // empty by default in .eqtraj; Tier 2 / debug only
    pub level: Option<u8>,
    pub con_known: bool,            // true only after ClientWorld::considered has a result
    pub con_color: Option<u8>,      // valid when con_known == true
    pub hostility: Hostility,
    /// Canonical target-eligibility verdict computed in Rust from hostility + active GoalDirective
    /// (never true for merchants, guards, quest NPCs, friendly players, corpses, or player pets).
    pub attackable: bool,
    pub hp_pct: Option<u8>,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading: f32,
    pub body_radius: f32,
    /// Computed directly in Rust via eq_network_game::abilities::in_melee_range (EQEmu Mob::CombatRange).
    pub in_melee_range: bool,
    pub melee_reach: f32,
    pub distance: f32,
    pub rel_bearing: f32,           // radians [-pi, pi] relative to self heading (0 = straight ahead)
    pub target_facing_rel: f32,     // radians [-pi, pi] whether actor faces us (0) or away (pi)
    pub posture: PostureKind,
    pub is_group_member: bool,
    pub is_hitting_me: bool,        // inferred from recent CombatHit events (decay ~5s)
    pub hitting_group_member: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupMemberObs {
    pub roster_index: u8,
    pub name: String,               // empty by default in .eqtraj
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
    pub clearance_rays: [f32; 8],   // 8 horizontal rays at 0°, 45°, ..., 315° relative to self heading, capped at 50
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AgentEvent {
    CombatHit {
        attacker_id: Option<u16>,
        defender_id: Option<u16>,
        damage: i32,                // 0 = miss/dodge/parry
        is_melee: bool,
    },
    ActionFeedback(FeedbackKind),   // TooFarAway, CannotSeeTarget, TargetDead, NotStanding, Stunned, AbilityNotReady
    ActorDied { spawn_id: u16, was_target: bool },
    SelfDied,
    SelfRespawned { zone: String },
    ZoneChanged { zone: String, admission_id: u64 },
    Chat { channel: ChatChannel, sender: String, text: String }, // omitted from default .eqtraj recordings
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
    pub origin_tick_id: u64,        // matches the tick_id that requested the action
    pub head: ActionHead,
    pub stage: ActionOutcomeStage,
}
```

### D. Structured Concurrent Action Contract (`action.rs`)
Replacing `Vec<CombatAction>` with a structured **`CombatIntent`** (one optional slot per orthogonal action head) aligns the runtime contract 1:1 with the factored neural policy heads:

```rust
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentIntent {
    pub locomotion: LocomotionIntent,
    pub combat: CombatIntent,
    pub social: Vec<SocialAction>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CombatIntent {
    /// At most one target-level command per tick (acts as target-mutation barrier when changing targets).
    pub target: Option<TargetAction>,
    /// Explicit auto-attack intent (Some(true) = AttackOn, Some(false) = AttackOff).
    pub auto_attack: Option<bool>,
    /// At most one canonical Ability per 100 ms tick.
    pub ability: Option<Ability>,
    /// Explicit posture transition (Stand | Sit).
    pub posture: Option<PostureChoice>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetAction {
    Select { spawn_id: u16, revision: u64 },
    Clear,
    Assist { member_spawn_id: u16, member_revision: u64 },
    Consider { spawn_id: u16, revision: u64 },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum LocomotionIntent {
    #[default]
    Idle,
    /// Direct continuous steering (clamped to [-1.0, 1.0]). Model mode 1.
    Steer { forward: f32, strafe: f32, turn: f32 },
    /// Chase / maintain melee arc around a pinned target via shared extracted pursuit logic. Model mode 2.
    StickTarget {
        spawn_id: u16,
        revision: u64,
        desired_range: f32,
        behind: bool,
    },
    /// Follow a navmesh path to a world coordinate via shared extracted route walker. Model mode 3.
    NavigateTo { x: f32, y: f32, z: f32, stop_radius: f32 },
    /// Runtime/heuristic-only helper; mapped to Steer via `applied_steer` in trajectories (not a model output mode).
    FaceHeading(f32),
}
```

### E. Batched Policy Trait & Session/Epoch Envelope (`ipc.rs`, `policy.rs`)

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentStepInput {
    pub agent_id: u32,
    pub session_id: u64,          // unique per process/world admission
    pub control_epoch: u64,       // increments on takeover, handback, disconnect, or zone change
    pub episode_id: u64,          // monotonic per agent; increments on spawn, death->respawn, zoning, disconnect
    pub tick_id: u64,
    pub episode_reset: bool,      // true at start of a new episode_id (resets GRU hidden state and RL trajectory)
    pub recurrent_reset: bool,    // true on episode_reset OR explicit handback (resets GRU hidden state)
    pub prev_tick_fallback: bool, // true if previous tick missed its deadline and used fallback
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

- **20 Hz (50 ms) simulation & network loop:** Drains `eq-network` events, advances `ClientWorld` and `eq-client-movement` using each agent's current `LocomotionIntent`, checks movement expiry timers, and executes validated discrete commands. Runs continuously even if the IPC socket stalls or disconnects.
- **10 Hz (100 ms) async IPC loop:** Runs on a dedicated background I/O thread / non-blocking socket. Sends `TickBatch` every 100 ms without waiting for the previous reply to block simulation.
- **Strict reply filtering (rejecting bad replies):** An `AgentActionReply` is applied **only if all four match** the agent's current state and the reply has not already been consumed:
  1. `reply.session_id == agent.session_id` (rejects previous-session replies)
  2. `reply.control_epoch == agent.control_epoch` (rejects pre-takeover / pre-handback / pre-disconnect replies)
  3. `reply.tick_id == agent.latest_sent_tick_id` and not already applied (rejects stale, duplicate, and out-of-order replies)
  4. Arrived within the **80 ms soft deadline** of `tick_sent_at`
- **Independent 300 ms movement expiry:** The 20 Hz simulation loop tracks `last_valid_locomotion_at: Instant` independently of socket timeouts. If **300 ms** elapse without a valid accepted movement decision (e.g., 3 missed 100 ms beats), locomotion transitions unconditionally to `LocomotionIntent::Idle` and releases movement keys.
- **Missed deadlines:** Any tick without a valid accepted reply by the 80 ms deadline sets `fallback_tick = true` on its `TrajectoryFrame` and `prev_tick_fallback = true` on the next `AgentStepInput`. **Never replay discrete `CombatIntent` or `SocialAction` commands on missed deadlines.**
- **IPC disconnect & reconnect:** If the socket closes or 2,000 ms pass with zero valid `ActionBatch` frames:
  1. All IPC-driven agents enter `LocomotionIntent::Idle` (within <=300 ms of last valid locomotion), clear queued discrete actions, and increment `control_epoch`.
  2. EQ sessions stay alive and safe (with an optional configurable `--disconnect-camp-secs` timeout, disabled by default in local eval arenas).
  3. The background IPC thread reconnects with exponential backoff; on reconnect it increments `episode_id` and `control_epoch`, sends a fresh `AgentStepInput` with `episode_reset = true` and `recurrent_reset = true`, and **never replays pre-disconnect combat or social commands**.

---

## 8. Causal Trajectory Recording & Recurrent-State Lifecycle (`record.rs`)

Both graphical `eq-client --record-trajectories <path>` and `ma-headless --record-trajectories <path>` write length-prefixed MessagePack frames (`.eqtraj`, optionally zstd-compressed on close):

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrajectoryFrame {
    pub schema_version: u16,
    pub agent_id: u32,
    pub session_id: u64,
    pub control_epoch: u64,
    pub episode_id: u64,
    pub tick_id: u64,
    pub episode_reset: bool,       // true on spawn, death->respawn, zone change, disconnect/reconnect
    pub recurrent_reset: bool,     // true on episode_reset OR explicit handback
    pub fallback_tick: bool,       // true if IPC answer was missed/late and runner fell back
    pub source: TrajectorySource,  // Human | HumanTakeover | Heuristic | Model(String)
    pub obs: AgentObservation,     // captured at tick t
    pub intent: AgentIntent,       // canonical single-choice-per-head actions in [t, t+1) for obs_t
    /// Overflow human actions if a human triggered >1 command in the same CombatIntent head within 100 ms.
    /// Empty for all policy/heuristic ticks; preserves full human input history while keeping `intent` 1:1 with model heads.
    pub extra_human_actions: Vec<CombatOverflowAction>,
    /// Actual low-level (forward, strafe, turn) in [-1, 1]^3 executed by eq-client-movement during [t, t+1).
    pub applied_steer: [f32; 3],
    /// Immediate validation verdicts and settled outcomes associated with this tick.
    pub action_outcomes: Vec<ActionOutcome>,
}
```

### Mandatory Causal Pairing & Human Multi-Action Reduction
- **Causal pairing (`obs_t` -> `[t, t+1)`):** The recorder snapshots `obs_t` at tick `t`, collects all inputs/actions emitted during `[t, t+1)` *after* `obs_t`, records `applied_steer` actually executed during `[t, t+1)`, and emits the frame at `t+1`. Never pair `obs_{t+1}` with actions from `[t, t+1)`.
- **Multiple human actions in one 100 ms sample:** Orthogonal actions (e.g., `Select` + `AttackOn` + `Kick`) fill separate fields of `CombatIntent` naturally. If a human triggers two actions in the **same** `CombatIntent` field within 100 ms:
  - `combat.target`: keep the **last** target action in `intent.combat.target`; push earlier ones into `extra_human_actions`.
  - `combat.auto_attack` / `combat.posture`: keep the **final** requested state in `intent`; push earlier transitions into `extra_human_actions`.
  - `combat.ability`: keep the **first accepted** ability in `intent.combat.ability`; push extra presses into `extra_human_actions`.

### Episode & Recurrent-State Lifecycle Table

| Transition | `episode_id` | `episode_reset` | `recurrent_reset` | `control_epoch` | Notes |
| --- | --- | --- | --- | --- | --- |
| Initial world admission | New (`+1`) | `true` | `true` | `+1` | Starts clean episode |
| `SelfDied` -> `SelfRespawned` | New on respawn | `true` on respawn | `true` on respawn | unchanged / `+1` | Death tick closes prior episode; respawn opens new episode |
| `ZoneChanged` | New (`+1`) | `true` | `true` | `+1` | Clears zone-local state & hidden state |
| EQ or IPC disconnect -> reconnect | New (`+1`) | `true` | `true` | `+1` | Discards stale replies; never replays actions |
| Manual **Takeover** (`HumanTakeover`) | **Unchanged** | `false` | `false` | **`+1`** | Preserves combat context for DAgger; discards late IPC replies |
| Explicit **Handback** | **Unchanged** | `false` | **`true`** | **`+1`** | Resumes from fresh observation with clean GRU hidden state |

---

## 9. Phase 1 Measurable Acceptance Criteria (Private Local EQEmu Only)

Phase 1 is complete when **all 7 milestones** pass on a private local EQEmu server:

1. **Movement extraction & shared gameplay core:** Route walking and target pursuit (~1,100+ lines from `eq-client-render`) are extracted into engine-free shared modules; `crates/eq-client-agent` and its committed `fixtures/v1/` golden fixtures pass both Rust and Python round-trip tests; both hosts enforce the local-EQEmu-only server lock and canonical `Ability` / `in_melee_range` / action-ordering rules.
2. **Graphical agent execution, immediate takeover & explicit handback:** Run `HeuristicMeleePolicy` (and an IPC-served policy) in graphical `eq-client`; demonstrate immediate manual takeover during active combat (including with an in-flight IPC request—verifying immediate halt, cancellation of queued actions, rejection of late replies, and `HumanTakeover` recording) and explicit handback resuming from a fresh observation with `recurrent_reset = true`.
3. **Mixed-host coordinated group (1 graphical + 2 headless):** Run one watched character in graphical `eq-client` alongside two `ma-headless` party members as a coordinated `MainTank` + 2 `MeleeDps` group using identical gameplay mechanics.
4. **6 concurrent headless agents sharing zone resources:** Run 6 simultaneous `ma-headless` characters in one process in a real EQ zone containing water and doors, sharing a single `Arc<ZoneAssets>` (`CollisionWorld` + `SizedMeshes`), with concurrent movement + auto-attack + melee abilities and zero "refused attack while moving" errors.
5. **30 minutes unattended solo & sustained group combat:** Demonstrate 30 minutes of unattended solo melee and sustained 3-character group combat covering positioning, chasing fleeing mobs, adds, `/assist`, tank aggro recovery (`Taunt`), melee abilities (`Recovery::Strike` respected), `Rest` sitting recovery, and death/respawn recovery.
6. **Python trajectory loading verified:** Load human, `HumanTakeover`, and heuristic `.eqtraj` recordings in Python; verify causal `obs_t` -> `[t, t+1)` pairing, `episode_id` / `episode_reset` / `recurrent_reset` / `fallback_tick` boundaries, stripped names/chat by default, `applied_steer`, `CombatIntent` labels, and `action_outcomes`.
7. **Batched IPC & fault-injection verified + cleanup PR landed:**
   - Exercise batched IPC across 6 concurrent agents under normal load (reporting separate serialization, loopback, inference, and end-to-end latency percentiles) AND under fault injection (deliberate >80 ms and >300 ms latency, disconnects/reconnects, stale/duplicate/out-of-order/previous-session/pre-takeover replies—verifying independent 300 ms `Idle` expiry and zero replayed combat actions).
   - Land the single cleanup PR retiring `apps/ma-agent`, agent-only `eq-client-script/src/control/` files, and obsolete MCP CI checks while keeping `--script-control`, `eqscript`, and ordinary UI/script tests green.
