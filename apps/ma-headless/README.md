# Windowless private test sessions

`ma-headless` runs one to 32 independent characters on an operator-authorized
private EQEmu test server. Each has its own SDK worker, world and command queue.
A shared simulation runs at 20 Hz and requests one batch of decisions at 10 Hz.

## Configure the process

Build with `cargo +1.99.0 build --locked -p ma-headless`. Supply the following
environment variables privately to the host process. Keep credentials out
of command lines, source files, logs and the policy service.

| Variables | Meaning |
| --- | --- |
| `EQ_PROTOCOL` | Must be `eqemu` |
| `EQ_LOGIN_HOST`, `EQ_LOGIN_PORT` | Numeric private or loopback address and nonzero port |
| `EQ_SERVER` | Private server selection |
| `EQ_ACCOUNT`, `EQ_PASSWORD`, `EQ_CHARACTER` | Login and preselected character for a single session |

For `--sessions 2`, replace the final three variables with two complete sets
suffixed `_1` and `_2`, such as `EQ_CHARACTER_1`. Continue numbering through
the requested count. Use distinct accounts and characters. The host validates
all slots before starting any game worker and locks SDK endpoints to local
addresses.

## Run

A standalone launch stays idle until camp. The default duration is 300 seconds.

```text
ma-headless --seconds 300
```

Selecting a policy authorizes unattended control. Supply the installation
directory for zone geometry. The default goal is `idle`. Use `--goal` for a
shared directive and repeat `--session-goal SLOT=GOAL` for overrides.

```text
ma-headless --eq-dir <installation> --sessions 2 --policy heuristic --goal idle --session-goal 2=follow:Leader,12
```

A named assist or follow goal waits for one matching live member of the
existing in-zone group. A changed spawn requires a new roster binding.
Camp and movement coordinates expire when the zone changes. Check `--help`
for roles, camp filters and rest thresholds. Camp filters apply only to
slots with a hold-camp goal after overrides. At least one slot must hold
camp to use filters. Missing geometry or incomplete observations pause
decisions for that slot.

When an assist finds no eligible opponent, the heuristic asks again three
seconds after the answer or timeout while the member remains alive in the
group. Seeing the member hit a new opponent can prompt an earlier request.

A character waiting for a route stands still while other slots keep
running. If the route fails, check standard error for the slot number
and reason. Navigation warnings are limited to one per slot every
30 seconds.

## Form one group before starting the clock

By default all sessions are independent. EQEmu clears group membership
when logging in from character select. With a policy and `--eq-dir`,
choose one setup mode to form a group after login.

* `--group` starts 2 to 6 characters. Slot 1 invites each other named slot
  once a matching player appears in the same zone. Start with one tank and
  two assistants. Replace Leader with slot 1's character name.
* `--group-leader Leader` starts 1 to 5 followers of a watched character.
  On the watched client, invite each follower manually once everyone has
  entered the same zone. Arm the watched character after the runner reports
  the group is ready.

```text
ma-headless --eq-dir <installation> --sessions 3 --group --policy heuristic --goal hold-camp:10,20,5,40,main-tank --session-goal 2=assist:Leader,melee-dps --session-goal 3=assist:Leader,melee-dps
ma-headless --eq-dir <installation> --sessions 2 --group-leader Leader --policy heuristic --goal assist:Leader,melee-dps
```

Replace the example coordinates with a safe camp in the chosen zone.
During setup, followers accept only a current invitation from the
configured leader and decline other invitations. The headless leader
declines all incoming invitations during setup. Only one invitation
can wait at a time. Let a decline finish before inviting a follower
from a watched client. Each queued invitation consumes that
peer's attempt for this login, including after a refusal or timeout. A new
launch starts a fresh setup. No automatic disband or retry occurs.

Setup allows two minutes after admission. All headless slots must see the
configured leader, exact membership and each peer in the zone before the
common run clock starts. The runner reports failure if it camps during
setup. Check the slot numbers and reasons on standard error for missing
members. Managed policies cannot change group membership during the run.

While the group forms, a character under attack uses the local melee
heuristic with an Idle goal. Only the character's own attackers are
eligible. An unknown attacker can delay camp but cannot authorize a
target. The runner keeps processing invitations. It sends no decisions
to an IPC model during setup. When every roster is confirmed, the
configured goals take over with a fresh observation. Recordings label
local defense as heuristic play even for an IPC launch.

## Inference and steering

To use a local inference service, select a loopback IPC endpoint instead
of `heuristic`. The service can reconnect while game sessions remain active.
Use `--disconnect-camp-secs` to shorten the camp deadline during an outage.

Steering expires 300 ms after the last accepted movement decision. The host
allows 20 ms for timer jitter and checks again before each 50 ms simulation
step. It releases steering early if the next planned step would reach the
deadline. This check neither runs an extra simulation step nor replays a
combat action. An OS stall can still delay the process beyond its wake time.

In a crowd the 24 nearby slots go to attackers first, then the current
target, then other actors by distance, with player corpses last. If more
than 24 attackers have complete observations, the slot logs the overflow
and keeps deciding. A missing fact about an attacker can still cause a pause.

Melee helpers hold their ground when their target turns on them. They
wait three seconds after the last victim evidence clears before circling
behind again. The built-in fighter can finish a wounded fleeing opponent
before resting, subject to the [chase limits](../../docs/agent-architecture-spec.md).

The windowless host advances the same movement playback clock as the
graphical client so that a completed step can hand control back to ground
movement. Observations still use the position accepted by the session.

```text
ma-headless --eq-dir <installation> --policy ipc://127.0.0.1:5000 --disconnect-camp-secs 30
```

### Measure loopback latency

Add `--ipc-timings client.csv` to an IPC run to reserve a new file. By
default there is no timing log. The host keeps up to 131,072 events and
2,097,152 individual answers in memory and writes them at shutdown. A
crash can leave an empty file. Overflow or a write failure fails the run.
The CSV excludes names and chat even with debug text enabled.

| event | start_ns | split_ns | end_ns |
| --- | --- | --- | --- |
| send | encode begins | encode ends | final byte written to socket |
| receive | read returns final byte | decode begins | decode ends |

Each row begins with `connection,batch_tick_id,event`. Connections count
from 1 per run. Times are monotonic nanoseconds from a common client
origin. Partial writes include waits between polls. Replies read together
share the read timestamp. Two columns follow the three timestamps.

- `session_id` comes from the lowest numbered slot in the **request**,
  even if a reply omits that slot or returns an old session. A receive
  without a matching send on this connection leaves the field empty.
- `answers` lists each decoded answer in wire order, for example
  `1=dropped|1=used|2=dropped`. Only a decision accepted by the slot's
  controller counts as `used`. Individual commands may still be refused.
  Filtered, late and rejected answers count as `dropped`. Sends and
  empty reply batches leave this field empty.

Use a fresh file per process. Match client and server rows by
`session_id` and `batch_tick_id`. This pair stays unique across warm-up
and relaunch even when the two logs number connections differently.
For clean samples, require one send and one receive. Count missing,
duplicate and dropped replies separately.
End-to-end time is receive end minus send start. Subtract the matching
server duration from receive start minus send end to estimate transport
plus polling and scheduling delay. Use durations because the clock
origins can differ.
Compute percentiles only after matching.

## Recording and shutdown

`--record-trajectories <new-file>` requires `--eq-dir`. Recording by itself
grants no control. Choose a new file in a private directory for the combined
session stream. Names and chat are redacted by default. Treat recordings as
private, especially with `--record-debug-text`. An incomplete, empty or
overflowed recording causes a failed exit. The file limit is 512 MiB.

Slots log in one at a time. The next login starts when the previous slot is
in the world, fails, or reaches its two-minute entry timeout. Independent slots
continue moving and deciding while the next one logs in. Each starts
its own `--seconds` clock (1 to 3600) when first admitted and ready. Time
spent entering the world does not consume that duration. The clock keeps
running across transfers. Choose enough time for later slots to join.
Managed groups start their shared clock after roster confirmation.

If entry fails, look for the slot number, last connection stage and fixed
failure category on standard error. Raw SDK errors may contain private
details and are omitted. A connection or protocol failure alone does not
identify a specific server refusal. No failed login is retried.

At the end of a run or a setup timeout the host waits up to 60 seconds
for incoming attacks to stop, using the policy's five-second quiet window.
Each character counts from the last swing at them, even if the attacker
switches targets.
After a confirmed `--group` start, all slots share that first wait.
Helpers keep assisting while any member is under attack. The local
heuristic handles defense without asking the model or starting new pulls.
Once the group is quiet, each slot releases movement and waits for the
character to stop before sitting and camping. Attacks during this wait
still trigger defense. Stopping counts toward the same 60 seconds on
both the first attempt and the retry.

Each camp allows 60 seconds for the server's logout reply. If a hit or
stun interrupts the first attempt before logout, the character stands
and has another 60 seconds to defend itself and help any groupmates
still fighting. Once quiet, it camps once more with a fresh 60 seconds
for the reply. A second interruption, another refusal,
a partial submission or a missing reply fails the slot. The host never
repeats a logout. Recording alone grants no combat control.
A failed game connection or unconfirmed camp fails that slot without stopping
its peers. Game workers do not reconnect. The process reports failure if any
slot failed.
