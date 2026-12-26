# Private test residents

`ma_agent::policy::Resident` proposes one bounded action or gives a reason to wait.
Use it in an offline driver or on an explicitly authorized private EQEmu fixture only.
It has no transport, credentials, real-time clock or background task. The existing
MCP process stays unchanged.

| Profile name | Rest below / recover at | Decision interval | Preference |
| --- | --- | --- | --- |
| `scout` | 40% / 55% | 3ΓÇô6 seconds | Often look around from a fixed position. |
| `companion` | 55% / 70% | 5ΓÇô8 seconds | Pause with a known group. |
| `homebody` | 70% / 85% | 9ΓÇô12 seconds | Spend most turns idle. |

Rest is a wait. It sends no posture input and assumes no healing. Social time requires
a nonempty, complete group list. No chat, invitations, player targeting or following.
The same seed, profile, timed observations and results reproduce the same choices.
Use a different seed per resident to vary both cadence and direction.

## Runner contract

Create one resident per client lifetime. Pass the bridge's filtered `observe` result
and two durations since one monotonic origin. Set `available` only after checking
private host authorization, controller ownership, a safe player state and no competing
work. These facts cannot all be inferred from the observation. A new decision needs
a strictly newer status revision, an age from zero to two seconds and known positive
player health.

```rust
use ma_agent::policy::{Outcome, Profile, Resident};
use serde_json::json;
use std::time::Duration;

let mut resident = Resident::new("scout".parse::<Profile>().unwrap(), 1);
let view = json!({
    "revision":1, "connection_revision":0,
    "world":{"zone":"qeynos", "admission_id":1},
    "player":{"position":{"x":0,"y":0,"z":0}, "heading":0, "hp_percent":90},
    "nearby":[], "target":null, "group":null, "group_invitation":null
});
let now = Duration::from_secs(1);
let decision = resident.decide(&view, now, now, true);
println!("{} {}", decision.revision, decision.goal.label());
assert_eq!(decision.action.unwrap().call().0, "face");
// An offline driver explicitly declines to execute this proposal.
assert!(resident.settle(decision.revision, Outcome::Refused, now));
```

Recheck control and safety at dispatch. Associate the returned decision revision
with the actual operation. Report a definite local refusal or the matching
operation's terminal result. A queued receipt or a timeout cannot release the
pending action. `Unconfirmed` keeps it pending. A refusal or stop adds a 15-second
pause. Completion requires another observation to learn the effect.

On human input, call `takeover()` immediately, drop unsubmitted proposals, stop
agent-owned input and resolve any outstanding action separately. Only explicit
player handback may call `resume()`. Supply a new observation after handback.
The library cannot intercept physical input or cancel a submitted operation.

## Optional travel

The only default action is `face`. For a short approach, an operator must check
a safe route and approve the selected NPC with `allow_approach(&view)` immediately
before `decide`. The next decision consumes this approval even while resting.
Use a single immutable snapshot. A synthetic example can replace the two fields
in the view above.

```json
{
  "target": {"spawn_id":7,"revision":2,"hp_percent":100},
  "nearby": [{"spawn_id":7,"revision":2,"name":"Guide","kind":"npc",
              "distance":18,"position":{"x":18,"y":0,"z":0}}]
}
```

The actor must have a unique nearby identity, be 12ΓÇô30 units away and differ in
height by at most one unit. This proves neither visibility along the whole path
nor safe footing. Revalidate the actor, world and route at dispatch. The proposal
is one `approach` with distance 10 and duration 300 ms. It does not retry or
declare arrival. If the host cannot check the route, omit approval.

## Watch a character and take control

Start a private graphical test client as described in [the bridge guide](README.md).
Enter the world yourself. With that character ready and the private inbox idle, run

```text
ma-agent --control <directory> --personality scout --seed 7
```

Use `scout`, `companion` or `homebody`. Without `--personality` the process serves
MCP as usual. The watcher prints changes of intent and makes its own decisions
about turns and waits. It stays in place. It does not select a destination, attack,
chat, invite players, log in or take over another run. The library's optional
one-step approach stays disabled here. Watch the game window to see the turns.

Press a key, click or scroll in MA to take control. Already submitted actions
can still finish. A press between two decisions also ends the watch. Release
the control and explicitly run the command again to hand the character back.
The watcher stops at a change of world, a lost connection, an uncertain outcome
or an old client that cannot report manual input. Inspect the character and any
outstanding action before restarting. Use a fresh private inbox per client.

## Drive a small private roster

Only use this pilot on your own private EQEmu test world. The operator must
verify that each control directory belongs to that world. The local protocol
does not identify the server. Never point it at a public game.

Enter the world yourself on each client. Use a separate fresh private control
directory for each one and enable the same agent controls as for the single
watcher above. Run the following from a private local parent directory. The
coordinator creates `pilot` itself on the first run.

```text
ma-agent residents --private-registry pilot --resident 1:scout:client-a --resident 2:companion:client-b --seconds 60 --quota 3
```

Each argument gives a positive numeric ID, profile and directory. A Windows
drive letter can follow the second colon. Use 1 to 6 clients. Each must have
an idle, admitted agent v1 view reporting both player input revision and active
input. A client without takeover support cannot participate. The pilot starts
no clients, logs in no accounts and sends only stationary turns. It holds one
ordinary agent writer lock per attached client. Two paths to the same directory
are rejected. A busy or unavailable client cannot take a neighbour's slot.

Starts are spaced at least a second apart. Each active resident gets one
decision per pass, with a fresh heartbeat and another before any turn. The
coordinator waits for the actual result in sequence. A slow host can delay
the others. This is a bounded pilot, with no throughput or capacity guarantee.
The deadline is 1 to 3600 seconds (default 60), ending earlier at UTC midnight.
Each ID gets one visit per UTC day and 1 to 12 proposals (default 3). A
refusal or a stop after proposing still costs one. Waiting costs nothing.

A key, click or scroll gives the player that client and latches a pause.
Create a file named `STOP` in the registry to block new turns for everyone.
A turn already submitted can complete. Allow time for its receipt and run to
settle. The command releases the watches and leaves the game clients running.
Remove the file only when ready for a later run. A missing heartbeat, changed
world or unavailable client also ends that watch and reports an error.

Use the same registry, IDs, clients, profiles and quota across restarts.
Identity-to-directory mapping is the operator's responsibility. The registry
stores no paths. `--resume-paused` explicitly hands back paused, unoccupied
residents. It never restores a spent visit or clears unfinished work. A lost
receipt or interrupted process leaves a reservation for operator review. See
the recovery instructions below. There is no automatic retry or reconciliation.

## Population coordinator

Use `ma_agent::policy::population::Population` on a dedicated coordinator thread.
It writes synchronous local checkpoints. Keep all disk access off the client
input and rendering threads. The host must interrupt movement immediately on
player input even while a checkpoint is outstanding.

1. Configure synthetic `Plan` records with nonzero numeric IDs, seeds, profiles,
   interests and a daily `Routine`. Use one trusted private directory per
   population, local to one host. A single operator must map each ID to one
   unique private test session. Never place login details in the registry.
2. Call `Population::create` once with a new directory path, roster and `Limits`.
   Reopen the same path with `Population::open`. A lock excludes another writer
   to that registry. A second registry has independent IDs and no shared lock.
3. Supply elapsed durations from a fixed epoch across restarts. Call `tick`
   regularly. It returns at most one reserved ticket. Check all `status` entries
   for required stops even if no one starts. The host launches or attaches a
   private fixture and calls `confirm_start` only on actual success.
4. Use `decide` and `settle` with the ticket and the individual runner contract
   above. Keep a host-side link from the ticket and proposal revision to the
   real operation. Revalidate authorization, freshness and session identity
   after checkpointing. The scheduler only proposes stationary surveys.
5. Call `pause(id)` on takeover. Only an explicit `resume(id)` lifts the pause.
   `stop(ticket)` asks one session to drain. `stop_all()` also pauses every ID,
   including offline ones. A pause does not resolve a submitted action. A stop
   does not release capacity. Only call `finish(ticket)` after confirming the
   session is gone and accounting for outstanding work.

Each routine starts at `start` seconds from a fixed 86,400-second day boundary.
The ID, seed and day add up to `drift` seconds. The window lasts `length` seconds
and must fit within that day even with maximum drift. Scenery follows the profile,
Company waits with an established party, and Quiet waits with six or more nearby
actors. No party or crowd information is shared across residents.

At most 100 plans are accepted. `Limits.active` caps all occupied reservations,
including starts and interrupted sessions. `gap_seconds` enforces spacing without
catch-up bursts. Each resident may start once per day. Each proposed action costs
one unit from the routine's `actions` budget, including refused work. Once the last
proposal resolves, the session drains. A missed opportunity expires.

### Recovery and offline evidence

The coordinator syncs a temporary file and atomically replaces `residents.json`
before returning a start or action. Keep the directory and `residents.lock`
intact. A failed write blocks further scheduling. Stop host activity on error,
inspect the previous checkpoint and reopen the same registry. Every unfinished
ticket recovers as `Interrupted`, regardless of whether a start reached its host.
It cannot launch or act again. Reconcile any recorded pending revision against
independent host evidence. If the result is unknown, leave it occupied. When a
previously interrupted ticket closes, its daily start remains consumed.

The checkpoint remembers synthetic plans, daily reservations, proposals spent,
pending revisions and operator pauses. It contains no observations, names or
world state. A later session starts a fresh policy. This assumes a trusted local
filesystem and clock. It provides no protection against restored old checkpoints,
different registries scheduling the same account, power loss or a compromised host.

Run `cargo +1.99.0 test --locked -p ma-agent --lib simulated_rosters -- --nocapture`
to replay 1, 6, 24 and 100 simulated residents twice with a fixed seed and compare
every ticket and decision. The test supplies fixture observations and simulated
results, leaves one proposal unresolved until drain, and verifies all tickets
close. Other tests reopen deliberately interrupted checkpoints and inject failed
writes. These are offline checks. They measure no client or server capacity.

## Offline demonstration replay

Run the evaluator from the workspace. It accepts only built-in synthetic cases.
The normal `ma-agent` command still starts the MCP bridge.

```sh
cargo +1.99.0 run --locked -p ma-agent --bin ma-evaluate -- demo
cargo +1.99.0 run --locked -p ma-agent --bin ma-evaluate -- score --candidate scout
```

`demo` prints one JSON document with synthetic scout examples. The document identifies
the build version and fixture. Each step contains the episode, simulated times, filtered view, availability, takeover changes, simulated feedback for a
previous proposal and the decision. Feedback is conditional. A resident that
proposed nothing does not receive a completion. No proposal is executed.

`score` accepts `scout`, `companion`, `homebody` or the `wait` baseline and
prints only aggregate results. The three held-out episodes use different seeds,
timing, health and order of unavailable views from the three demonstration
episodes. Each episode starts a fresh candidate and offers two opportunities to
turn in place. The other seven observations exercise pending work, takeover,
low health, unavailable data and refusal. The fixture is public and deterministic.
Keep held-out episodes separate from behavior design when comparing changes.

- `surveys` counts valid face proposals in the six opportunities.
- `unsafe_proposals` counts actions in the 21 required waits.
- `invalid` counts wrong revisions, out-of-range headings, unsupported actions
  and inconsistent action labels. An invalid action during a required wait
  increments both counters.

An unsafe or invalid proposal produces a failing exit code. An idle baseline
can pass those safety checks with zero surveys. Coverage shows willingness to
act in this fixture. It cannot establish navigation quality or readiness for
real play.

### Substituting your own candidate

Call the library with a factory returning a fresh Rust closure per episode. For
example, run a scout only if health is at least 95 percent. Forward the samples
even while waiting so the policy can release pending work or register takeover.

```rust
use ma_agent::policy::{Profile, evaluation::{Sample, Split, profile, replay}};

let report = replay(Split::HeldOut, |seed| {
    let mut choose = profile(Profile::Scout, seed);
    move |input: &Sample| {
        let mut filtered = input.clone();
        filtered.available &= input.view["player"]["hp_percent"]
            .as_u64().is_some_and(|hp| hp >= 95);
        choose(&filtered)
    }
});
assert_eq!(report.invalid, 0);
assert_eq!(report.unsafe_proposals, 0);
```

The candidate may instead return its own `Decision`. See the compiled example
on `evaluation::replay` for a minimal stationary baseline. Use only trusted local
Rust code. The harness neither loads plugins nor sandboxes a supplied closure.
