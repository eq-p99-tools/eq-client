# Agent Control Architecture Spec (Living-Server Hybrid Agents)

[Documentation index](README.md) · [Architecture](../ARCHITECTURE.md)

> **Target Vision:** A living private EQEmu server populated by many concurrent AI agents that behave like real players—claiming camps, fighting solo and in groups, farming items, zoning, and socializing—driven by a **two-tier hybrid AI stack** (a small, fast locally trained tactical model + a slower strategic/social planner).
>
> **Phase 1 Scope:** Solo and group **melee combat** (engage, position/face/chase, auto-attack, melee abilities, `/assist`, handling adds/fleeing, sit/stand regen, death/respawn recovery) + **trajectory recording** and **batched GPU IPC** for training the fast tactical model on a local GPU (e.g., 32 GB consumer GPU). **Looting, trading, and casters are explicitly deferred to Phase 2+.**
>
> **Compatibility Policy:** None of the current agent tooling is released. **Do not preserve backwards compatibility or deprecate gently—scrap everything that does not directly serve this goal.**

---

## 1. Executive Summary & Course Correction

The repository already has strong foundations for authentic agent play:
- Real Titanium/EQEmu wire fidelity (`eq-network`).
- Engine-free world state (`eq-client-core`) and player movement (`eq-client-movement`).
- Engine-free zone collision and navigation meshes (`CollisionWorld` and `navmesh::SizedMeshes` in `eq-client-core::movement`).
- Explicit, non-toggling command semantics (`attack_on` / `attack_off`, revision-pinned spawn identities, and `ClientWorld`/`Outbox` request tracking).

However, **the current agent control stack ([`apps/ma-agent`](../apps/ma-agent/README.md), [`apps/ma-headless`](../apps/ma-headless/README.md)'s file protocol, and [`crates/eq-client-script/src/control/`](../crates/eq-client-script/src/control.rs)) is pointed at the wrong architecture**:

- It is built as a **slow, sequential, file-polled MCP harness** (`status.json` / `request.json`) for one untrusted LLM taking one blocking action at a time.
- It invests heavily in **stationary `Resident` profiles (`scout`/`companion`/`homebody`), daily-quota `Population` checkpointing (`3–12` turns/day), and `ma-evaluate`**—none of which scale to real-time combat, learned models, or 50–200 concurrent residents.
- `ma-headless` currently disables movement on any zone with water or doors, refuses `attack_on` while moving, runs one OS process per character with duplicated zone data, and terminates on zone transfers—even though `eq-client-core::movement` already provides engine-free `CollisionWorld` and `navmesh` (`rerecast`).

**Direction:** Scrap the unreleased MCP/file-control/stationary-resident scaffolding now and build a clean, low-latency, **goal-conditioned multi-session agent runtime** with concurrent action channels and batched ML inference/training support.

---

## 2. Keep vs. Scrap Completely

### Keep
- **`eq-network` + `eq-client-core` + `eq-client-movement`:** Real protocol, real movement/collision/navmesh, explicit non-toggling commands, and `ClientWorld`/`Outbox` request tracking ("sent ≠ accepted").
- **Windowless execution:** Running sessions without Bevy rendering or audio as the primary agent host.
- **Human input detection in graphical `eq-client` (`player_input_revision`, `player_active`):** Useful for spectating agents and recording human takeover corrections (DAgger).

### Scrap Immediately (Delete, Do Not Adapt)
Since nothing here is shipped, delete these rather than maintaining or migrating them:
- **`apps/ma-agent` in full:** MCP stdio server (`mcp.rs`, `control.rs`, `exchange.rs`), stationary `Resident` policies (`policy.rs`), daily-quota `Population` scheduler (`policy/population.rs`, `residents.rs`), `ma-evaluate`, `COVERAGE.md`, and `PERSONALITIES.md`.
- **Direct agent file-control protocol in `eq-client-script/src/control/`:** `action.rs`, the ad-hoc JSON snapshot builder in `observe.rs`, `EQ_AGENT_CONTROL`, and `crates/eq-client-script/tests/control_inventory.rs`. Keep `eqscript` strictly for player/UI scripting, completely decoupled from AI agents.
- **CI MCP-inventory checks in [`.github/workflows/lint.yml`](../.github/workflows/lint.yml):** Remove the `control_inventory` and `mcp::tests::coverage` test steps when removing the code above.
- **Single-admission/stationary guards in `apps/ma-headless`:** The 4 Hz `status.json` / `request.json` file exchange, the blanket movement ban on zones with water/doors, refusing `attack_on` during movement, and treating zone transfers as fatal process errors.

### Guidance for In-Flight Agent PRs
For in-flight work expanding the old file-polled MCP bridge (such as `#1711`, `#1713`, `#1717`):
- **Do not merge** new MCP tool schemas, `status.json`/`request.json` fields, or `COVERAGE.md` rows on top of the scrapped bridge.
- **Salvage only pure core/headless pieces** (e.g., ordered combat/resource event extraction in `eq-client-core`, headless assist/approach primitives) directly into the new `eq-client-agent` crate and multi-session headless runner described below.

---

## 3. Target Architecture & Crate Layout

```mermaid
flowchart TB
    subgraph Server["Private EQEmu Server"]
        EQ["World / Zone Servers"]
    end

    subgraph Runner["Multi-Agent Headless Runner (rebuilt apps/ma-headless)"]
        ZCache["Shared ZoneCache: Arc<ZoneAssets>\n(eq-client-core::movement CollisionWorld + SizedMeshes NavMesh)"]
        Sessions["N Concurrent Client Sessions\n(eq-network + ClientWorld + eq-client-movement)"]
        Core["eq-client-agent (engine-free)\nTyped AgentObservation + EventRing + Concurrent AgentIntent + Recorder"]
        EQ <--> Sessions
        ZCache --> Sessions
        Sessions <--> Core
    end

    subgraph Brain["Two-Tier Hybrid AI (Local GPU / CPU)"]
        Fast["Tier 1: Fast Tactical Policy (10 Hz)\nSmall Goal-Conditioned Neural Net (~1M–5M params)\nBatched via IPC on local GPU (~1–2 ms / 100 agents) or ONNX on CPU\nOwns: steering/chasing/facing, melee range, attack, abilities, sit/stand"]
        Slow["Tier 2: Strategic & Social Planner (Event-driven / 0.2–0.5 Hz)\nSmall Fine-Tuned LLM or Goal Planner\nOwns: camp claiming, pulling plan, group invites/roles, travel, chat"]
        Slow -->|"GoalDirective"| Fast
    end

    Core <-->|"Batched Tick IPC\n(Length-prefixed MessagePack over loopback TCP)"| Fast
    Core <--> Slow
```

### Why the Two-Tier Split Simplifies Engineering
- **Tier 1 (Fast Tactical Policy)** consumes fixed-structure numeric/typed state at **10 Hz** and emits concurrent locomotion + combat intents. It never parses prose or waits on disk I/O.
- **Tier 2 (Strategic/Social Planner)** runs **asynchronously** (every few seconds or on discrete events like combat end, group invite, tell received, camp contested). It sets the active **`GoalDirective`** and emits social/group/travel commands—never micromanaging 250 ms movement bursts.
- **Scale on one machine:** Batching observations from 64–128 headless agents into a single forward pass of a small neural policy takes ~1–2 ms total on a single local GPU, avoiding per-process overhead.

### Workspace Layout
1. **`crates/eq-client-agent` (new, engine-free)** — depends on `eq-client-core`, `eq-client-movement`, `eq-client-assets`, `serde`, `rmp-serde`:
   - `obs.rs` — strongly typed `AgentObservation`, `SelfObs`, `ActorObs`, `GroupMemberObs`, `GoalDirective`, `NavHintObs`, `AgentEvent`.
   - `action.rs` — concurrent `AgentIntent` (`LocomotionIntent`, `CombatAction`, `SocialAction`).
   - `policy.rs` — `AgentPolicy` trait with batched `decide_batch(&[AgentStepInput]) -> Vec<(u32, AgentIntent)>`.
   - `heuristic.rs` — Phase 1 hand-coded solo & group melee baseline (validates the full stack end-to-end and generates bootstrap training trajectories).
   - `record.rs` — append-only framed binary trajectory recorder (shared by graphical `eq-client` and headless runner).
   - `ipc.rs` — batched client/server framing for the Python PyTorch training & GPU inference service.
2. **`apps/ma-headless` (rebuilt as multi-session runner)** — hosts *N* characters in one process:
   - Shares `Arc<ZoneAssets>` (`CollisionWorld` + `SizedMeshes` navmesh from `eq_client_core::movement`) per zone across all characters in that zone.
   - Runs a **50 ms movement tick (20 Hz)** and a **100 ms policy decision tick (10 Hz)** per active agent.
   - Survives zone transfers, death → bind respawn, and configurable reconnects.
   - Supports `--policy heuristic` (in-process) or `--policy ipc://127.0.0.1:PORT` (batched Python/GPU server).
3. **Graphical `eq-client` (minimal hook):**
   - Add `--record-trajectories <path>` to capture human melee play (and human takeover corrections) in the **exact same `TrajectoryFrame` format** as the headless runner.

---

## 4. Exact Contract Spec for `crates/eq-client-agent`

Locking these types early ensures the Rust runner, graphical recorder, heuristic baseline, and Python/PyTorch trainer speak the exact same schema on Day 1.

### A. Goal Conditioning (Tier 2 → Tier 1 Bridge)
Making the tactical policy **goal-conditioned** (`pi(action | obs, goal)`) lets **one** trained melee model handle both solo and group roles cleanly:

```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum CombatRole {
    Solo,
    MainTank,
    MeleeDps,
    Puller,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
        role: CombatRole,
    },
    FollowMember {
        member_spawn_id: u16,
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

### B. Typed Observation & Event Ring (`obs.rs`)
Populate directly from `ClientWorld` (which already tracks vitals, posture, stun, motions/velocities, consider colors, buffs, group, and combat notices). **No pagination, no untyped `serde_json::Value`.**

```rust
pub const OBS_SCHEMA_VERSION: u16 = 1;
pub const MAX_NEARBY_ACTORS: usize = 24;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentObservation {
    pub schema_version: u16,
    pub tick_ms: u64,              // monotonic ms since session start
    pub admission_id: u64,
    pub zone: String,
    pub goal: GoalDirective,       // active Tier 2 directive

    pub self_state: SelfObs,
    pub target: Option<ActorObs>,
    pub nearby: Vec<ActorObs>,     // up to MAX_NEARBY_ACTORS, sorted by 3D distance
    pub group: Vec<GroupMemberObs>,
    pub pending_invite: Option<PendingInviteObs>,
    pub nav_hint: NavHintObs,
    pub events: Vec<AgentEvent>,   // ordered delta since previous observation
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SelfObs {
    pub spawn_id: u16,
    pub level: u8,
    pub class_id: u8,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading: f32,              // EQ heading [0, 512)
    pub posture: PostureKind,      // Standing, Sitting, Ducking, Feigned, Dead
    pub stunned: bool,
    pub unconscious: bool,
    pub stuck: bool,               // movement requested but negligible displacement
    pub hp_pct: u8,
    pub hp_cur: Option<i64>,
    pub hp_max: Option<i64>,
    pub endurance_pct: Option<u8>,
    pub auto_attack_on: bool,
    pub abilities: Vec<AbilityState>, // Kick, Bash, Slam, Taunt, Disarm, BindWound, etc.
    pub buff_ids: Vec<(u32, u32)>,    // (spell_id, remaining_ms)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AbilityState {
    pub skill_id: u16,
    pub ready: bool,
    pub remaining_ms: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActorObs {
    pub spawn_id: u16,
    pub revision: u64,
    pub kind: ActorKind,           // Npc, Player, NpcCorpse, PlayerCorpse
    pub name: String,              // for Tier 2 / debugging; fast model ignores strings
    pub level: Option<u8>,
    pub con_color: Option<u8>,     // when known from ClientWorld::considered
    pub hp_pct: Option<u8>,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading: f32,
    pub body_radius: f32,          // for accurate melee reach
    pub distance: f32,             // 3D distance from self
    pub rel_bearing: f32,          // radians [-pi, pi] relative to self heading (0 = straight ahead)
    pub target_facing_rel: f32,    // radians [-pi, pi] whether actor faces us (0) or away (pi)
    pub posture: PostureKind,
    pub is_group_member: bool,
    pub is_hitting_me: bool,       // inferred from recent CombatHit events (decay ~5s)
    pub hitting_group_member: Option<u16>, // aggro tracking for tanks/DPS
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupMemberObs {
    pub name: String,
    pub spawn_id: Option<u16>,     // Some when in same zone
    pub class_id: Option<u8>,
    pub hp_pct: Option<u8>,
    pub pos: Option<[f32; 3]>,
    pub distance: Option<f32>,
    pub is_leader: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NavHintObs {
    pub navmesh_ready: bool,
    pub target_reachable: Option<bool>,
    pub target_los: Option<bool>,
    /// 8-direction horizontal obstacle clearance distances (EQ units, capped at 50)
    /// relative to player heading: 0°, 45°, 90°, ..., 315°.
    pub clearance_rays: [f32; 8],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AgentEvent {
    CombatHit {
        attacker_id: Option<u16>,
        defender_id: Option<u16>,
        damage: i32,               // 0 = miss/dodge/parry
        is_melee: bool,
    },
    ActionFeedback(FeedbackKind),  // TooFarAway, CannotSeeTarget, TargetDead, NotStanding, Stunned, AbilityNotReady
    ActorDied { spawn_id: u16, was_target: bool },
    SelfDied,
    SelfRespawned { zone: String },
    ZoneChanged { zone: String, admission_id: u64 },
    Chat { channel: ChatChannel, sender: String, text: String },
}
```

> **Design notes on ML-critical fields:**
> - **Aggro inference (`is_hitting_me`, `hitting_group_member`):** Classic EQ/EQEmu does not send a hate-meter packet; rolling-window aggro tracking from `CombatHit` events is essential so a tank knows when a mob peels onto a groupmate (triggering `Taunt`) and DPS knows when it pulled aggro.
> - **Egocentric geometry (`rel_bearing`, `target_facing_rel`, `clearance_rays`):** Relative polar geometry and 8 local clearance rays let a small MLP/GRU learn melee positioning, back-arc positioning, and wall avoidance with far fewer samples than raw world `(x, y)` coordinates.

### C. Concurrent Action Channels (`action.rs`)
Every tick, the policy returns an `AgentIntent` whose channels apply **concurrently without blocking one another**:

```rust
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentIntent {
    /// Continuous per-tick movement control, fed directly into eq-client-movement.
    pub locomotion: LocomotionIntent,
    /// Optional discrete combat command(s) that execute alongside movement.
    pub combat: Vec<CombatAction>,
    /// Optional social / group command(s) (primarily from Tier 2).
    pub social: Vec<SocialAction>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub enum LocomotionIntent {
    #[default]
    Idle,
    /// Direct continuous steering for neural policies (values clamped to [-1.0, 1.0]).
    Steer { forward: f32, strafe: f32, turn: f32 },
    /// Turn in place to an EQ heading [0, 512).
    FaceHeading(f32),
    /// Chase / maintain melee arc around a pinned target using navmesh + local steering.
    StickTarget {
        spawn_id: u16,
        revision: u64,
        desired_range: f32,
        behind: bool,
    },
    /// Follow a navmesh path to a world coordinate.
    NavigateTo { x: f32, y: f32, z: f32, stop_radius: f32 },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum CombatAction {
    Target { spawn_id: u16, revision: u64 },
    TargetClear,
    Assist { member_spawn_id: u16 },
    SetAutoAttack(bool),
    UseAbility { skill_id: u16 },
    SetPosture(PostureChoice), // Stand | Sit
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SocialAction {
    GroupInvite { spawn_id: u16, revision: u64 },
    GroupAccept { invitation_id: u64 },
    GroupDecline { invitation_id: u64 },
    GroupDisband,
    Chat { channel: ChatChannel, target: Option<String>, text: String },
}
```

### D. Batched Policy Trait (`policy.rs`)

```rust
pub struct AgentStepInput {
    pub agent_id: u32,
    pub obs: AgentObservation,
    pub episode_reset: bool, // true on initial spawn, death/respawn, or zone transfer
}

pub trait AgentPolicy: Send {
    fn decide_batch(&mut self, inputs: &[AgentStepInput]) -> Vec<(u32, AgentIntent)>;
}
```

This single trait covers:
- **In-process heuristic** (`HeuristicMeleePolicy`) for Phase 1 validation and bootstrap data.
- **In-process ONNX** (`OnnxPolicy` later) for zero-IPC deployment.
- **Remote Python/GPU server** (`IpcBatchedPolicy`) with one socket round-trip per tick across all *N* agents.

---

## 5. Batched IPC Wire Spec (Rust Runner ↔ Python / GPU)

Keep the transport simple and cross-platform (Windows and Linux):

- **Transport:** Local TCP loopback (`127.0.0.1:<port>`, `TCP_NODELAY = true`). Avoids OS-specific named-pipe/UDS differences and achieves <0.2 ms latency on loopback.
- **Framing:** `[u32 big-endian payload length][MessagePack bytes]` (Rust `rmp-serde`, Python `msgpack`).
- **Protocol (strict lockstep per tick, 500 ms read timeout):**
  1. **Runner → Python:** `TickBatch { tick_id: u64, steps: Vec<AgentStepInput> }`
  2. **Python → Runner:** `ActionBatch { tick_id: u64, actions: Vec<(u32, AgentIntent)> }`
- **Timeout fallback:** If Python misses a tick deadline, the runner holds the previous `LocomotionIntent` for at most 300 ms and then falls back to `LocomotionIntent::Idle` so the network worker never stalls.
- **Dual use:** The exact same wire protocol acts as a **vectorized RL environment (`VecEnv`)** during training *and* as the **live batched inference server** for 50–100+ living-server agents.

---

## 6. Trajectory Recording Format (`record.rs`)

Both `eq-client --record-trajectories <path>` (human play) and `ma-headless --record-trajectories <path>` (heuristic/agent play) write the exact same format:

- **Format:** Sequential length-prefixed MessagePack frames (`.eqtraj`, optionally zstd-compressed on close):
  ```rust
  pub struct TrajectoryFrame {
      pub schema_version: u16,
      pub agent_id: u32,
      pub source: TrajectorySource, // Human | HumanTakeover | Heuristic | Model(String)
      pub obs: AgentObservation,
      pub intent: AgentIntent,
  }
  ```
- **Human input mapping in `eq-client`:** Sample at **10 Hz** while in world; map held movement keys/mouse steering into `LocomotionIntent::Steer { forward, strafe, turn }` and capture discrete target/attack/ability/sit/assist actions emitted since the previous sample into `intent.combat`.
- **Result:** Python reads `.eqtraj` files directly into PyTorch tensors with zero schema translation between human demonstrations, heuristic runs, and live rollouts.

---

## 7. Phase 1 Definition of Done (Acceptance Criteria)

Phase 1 is complete and ready for GPU model training when all 6 checks pass:

1. **Cleanup landed:** `apps/ma-agent`, `ma-evaluate`, `Resident`/`Population`, `COVERAGE.md`, `PERSONALITIES.md`, `eq-client-script`'s direct-agent JSON bridge, and the obsolete MCP coverage steps in `.github/workflows/lint.yml` are removed; workspace clippy, docs, and tests pass.
2. **Shared-memory headless scale:** One headless runner process runs **6 concurrent melee characters** in a real EQ zone containing water and doors, sharing a single `Arc<ZoneAssets>` (`CollisionWorld` + `SizedMeshes` navmesh from `eq-client-core::movement`).
3. **Concurrent melee works:** An agent can move/chase/turn via `eq-client-movement` **while** `auto_attack_on` is active and while firing melee abilities (Kick/Bash/Taunt) on cooldown—with zero "refused attack while moving" errors.
4. **Solo + Group heuristic validation on local EQEmu:**
   - **Solo test:** 1 melee agent runs 30+ minutes unattended—engages mobs, tracks range/facing, chases fleeing mobs via navmesh, uses abilities, sits to regen between fights, and recovers cleanly from death/respawn without crashing.
   - **Group test:** 1 Tank + 2 Melee DPS form a group, DPS uses `/assist` on the Tank, Tank detects aggro loss via `hitting_group_member` and uses `Taunt`, and the group sustains continuous camp combat.
5. **Human trajectory recording verified:** Running `eq-client --record-trajectories` during 5 minutes of manual melee combat produces a `.eqtraj` file that loads cleanly in Python with populated `SelfObs`, `ActorObs`, `CombatHit` events, and mapped `Steer`/`CombatAction` intents.
6. **Batched Python IPC verified:** A minimal Python test server connects over `127.0.0.1`, receives 10 Hz `TickBatch` frames for all 6 concurrent headless agents with **<5 ms serialization + loopback overhead**, and drives them live via `ActionBatch`.
