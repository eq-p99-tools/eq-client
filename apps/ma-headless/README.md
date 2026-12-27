# Windowless private test client

`ma-headless` runs one preselected character with the normal Rust SDK and
client world state. It has no window, renderer or sound device. Only use it
on an operator-authorized private EQEmu test server.

## Start a session

Build with `cargo +1.99.0 build --locked -p ma-headless`. In the host process
environment set `EQ_AGENT_CONTROL=1`, `EQ_PROTOCOL=eqemu`, `EQ_LOGIN_HOST`,
`EQ_LOGIN_PORT`, `EQ_SERVER` and `EQ_CHARACTER`. Supply `EQ_ACCOUNT` and
`EQ_PASSWORD` only to this process. Keep credentials out of commands, scripts,
the control directory and the [agent bridge](../ma-agent/README.md).

Use a private, user-only parent directory. The last component must not exist.
A launch also needs the explicit local-test flag.

```text
ma-headless --local-test --script-control <new-directory> --seconds 300
```

The SDK enforces local endpoints. Reconnect is off. The host allows two
minutes to enter, runs for 1 to 3600 seconds after admission (default 300),
then requests a normal seated camp once. It stops on loss of its original
admission. Use a new process and directory for another session.

## Optional CPU zone data

Add `--eq-dir <installation>` to read the admitted zone on a background thread.
Without it the host reads no game assets. In `status.json`, `session.zone.state`
advances from `waiting` to `loading`, then `ready` or `unavailable`. A ready zone
contains static terrain and placed solids from the default layout. The optional
`static_floor_z` samples up to 16 units below the received player origin.
It does not move the character or establish a walkable route.

`body` requires a matching installed model, current character form, posture
and region. `movement_inputs` reports whether the shared speed calculation
can resolve the current inputs without a spell catalog. Neither is a movement
grant. This host does not load dynamic obstacles or navigation data.

## Control

Attach one controller to the new directory. The same version 1
`status.json` and `request.json` exchange reports admission, player position,
health when known, current target and up to two pages of twelve nearby
actors. Call `nearby_page` with the revision in `observe.nearby_next`
when present. Both pages describe one observation. These are
received positions, with no screen or terrain visibility test.

Read `session.capabilities` before acting. Every typed action must match the
current world and a published observation from the last two seconds.

For `target`, select one of the observed nearby actors. The host requires a
settled empty cursor and checks that the same actor is still available with
the same revision. The normal name lookup must also choose that actor. This
is name selection without a screen click. A completed selection records
`transport_submission`. Server acceptance remains unknown.

For `group_invite`, pass the selected player's `spawn_id` and `revision`.
For `group_accept`, pass the `id` from `group_invitation` as `invitation_id`.
Both commands use the observed and current state. An incoming offer cannot
turn an invitation into an acceptance. A replacement offer needs a new
observation even when the same player sent it.

A completed group request reports `local_queue`. Check `group` for the
received roster before proceeding. The invitation can clear before the
roster arrives, and the leader can still be unknown.

For `say`, read the [nearby speech limits](../ma-agent/README.md#speak-to-nearby-characters).
The action uses common speech in the current zone. Local queueing is all the
reported completion establishes.

For `attack_on`, pass the `spawn_id` and `revision` from the selected target
in `observe`. The same actor must still be selected at dispatch. Use
`attack_off` with no arguments, even if the target has cleared. A clear
alone leaves auto attack on. Both actions report `local_queue` only when
the command enters the queue. Asking for the current state returns
`attack_unchanged` and sends nothing.

Read `combat.attack_on` for local intent. If a selected actor dies or
despawns, the client turns attack off and queues a stop. When the queue
is full, only this automatic stop waits for space. Check `off_pending`
before making another request. While a move is running, the host refuses
manual attack requests. An automatic stop still goes through while
a move awaits its worker reply. These fields cannot confirm a server
toggle or a hit.

Use `--eq-dir` to load the local spell definitions. Check `combat.can_cast`,
the selected actor and a ready gem before using `cast`. Stand first. The
host checks the observed spell, class, level, aim and reuse timer before
queueing the gem. It refuses to redirect a spell to an unobserved pet.
For `interrupt`, use the active spell ID and cast revision. Missing spell
data, a mount or unknown buff effects can prevent a safe interruption.
A queue receipt or worker settlement cannot establish a hit or a heal.

For `camp`, the initial receipt only means the requests entered the queue. The final file keeps the run result
and `session.camp` evidence. Only a logout reply to the requested camp
produces success. Refusal, loss of the worker, a local close or a minute
without a reply fails the session. Check server state separately if in doubt.

## Optional movement on dry terrain

For a known static test area, add both `--eq-dir <installation>` and
`--allow-movement`. This enables speed reports. Wait for `move` in
`session.capabilities` before requesting a move. Use a fresh observation
after each action. The observed position, placement and accepted speed
report must still match at dispatch.

The host loads the default installed player model and requires a known
standing posture, empty cursor, no active buffs, complete speed
inputs and the worker's matching positive grant. It withholds movement on
zones containing liquid regions or with any received doors or carriers.
Use only areas known to be free of dynamic obstacles. An empty door list
cannot prove the server has finished describing the zone.

The typed `move` action supports forward, back, strafe and turn. The typed
`face` action takes an integer heading from 0 to 511 under the same guards.
It turns in place for up to five seconds and needs a matching worker result
within half a heading unit of the goal. If already aligned, it reports
`observed_heading` without sending a turn.

The host uses the normal movement controller, with a virtual view aligned to the
received heading. A stop request for any movement run releases its input.

For `approach`, select a target and observe again. Give a horizontal range
of 1–100 EQ units and a duration of 1–5000 ms. The host turns before walking
forward. Changing or losing the selection releases input. Expiring outside
range fails. Check `observed_range` after the queued steps settle. It
describes horizontal separation from the same actor in local state.
Vertical reach, line of sight and server acceptance remain unconfirmed.
Other actions must wait for release and outstanding local replies. A stop receipt means
release was requested. Wait for the terminal run result.

Allow time for the 50 ms host tick and the movement sampling interval.
Very short requests may expire without taking a step. A completed run
records `local_worker_motion` when all posted steps received local replies
and the player changed position or heading. This does not establish server
acceptance, distance or arrival. An interruption, worker refusal or missing
reply disables further motion in that session. Read `session.movement.state` and the run
result before continuing.

There is no route planning, swimming, airborne travel, zone crossing or
handling of doors, lifts and boats. This host does not take arbitrary
scripts, GUI requests or spells.
It has no interactive character selection or persistent world handoff.
