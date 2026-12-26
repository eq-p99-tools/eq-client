# Private test residents

`ma_agent::policy::Resident` proposes one bounded action or gives a reason to wait.
Use it in an offline driver or on an explicitly authorized private EQEmu fixture only.
It has no transport, credentials, real-time clock or background task. The existing
MCP process stays unchanged.

| Profile name | Rest below / recover at | Decision interval | Preference |
| --- | --- | --- | --- |
| `scout` | 40% / 55% | 3–6 seconds | Often look around from a fixed position. |
| `companion` | 55% / 70% | 5–8 seconds | Pause with a known group. |
| `homebody` | 70% / 85% | 9–12 seconds | Spend most turns idle. |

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

The actor must have a unique nearby identity, be 12–30 units away and differ in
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
