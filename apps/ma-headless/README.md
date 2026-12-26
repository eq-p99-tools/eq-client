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
health when known, current target and up to twelve nearby actors. These are
received positions, with no screen or terrain visibility test.

Read `session.capabilities` before acting. Every typed action must match the
current world and a published observation from the last two seconds.

For `target`, select one of the observed nearby actors. The host requires a
settled empty cursor and checks that the same actor is still available with
the same revision. The normal name lookup must also choose that actor. This
is name selection without a screen click. A completed selection records
`transport_submission`. Server acceptance remains unknown.

For `say`, read the [nearby speech limits](../ma-agent/README.md#speak-to-nearby-characters).
The action uses common speech in the current zone. Local queueing is all the
reported completion establishes.

For `camp`, the initial receipt only means the requests entered the queue. The final file keeps the run result
and `session.camp` evidence. Only a logout reply to the requested camp
produces success. Refusal, loss of the worker, a local close or a minute
without a reply fails the session. Check server state separately if in doubt.

This host does not take arbitrary scripts, GUI requests, movement or combat.
It has no interactive character selection or persistent world handoff.
