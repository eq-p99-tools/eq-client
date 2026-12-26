# Private play coverage

Use these tools only with an operator-authorized private test world. Run
`session_state` to identify the host. Its `capabilities` are action names,
not permission to act on a particular character. The graphical client reports
its implemented actions even at login. The headless client can narrow the set
as conditions change. Neither list replaces the current observation or the
checks at dispatch. Read tools and the request to stop your own run are separate.

| Tool | Graphical | Windowless | Evidence to check |
| --- | --- | --- | --- |
| `session_state` | yes | yes | Phase, connection, admission and available action names. |
| `observe` | yes | yes | Recheck connection, world and actor revisions. Missing health is unknown. |
| `operation` | yes | yes | Ask about your own run. A local receipt alone proves no server effect. |
| `stop` | own run | own move or face | Confirm the terminal phase. A submitted effect may still happen. |
| `enter_world` | yes | no | Check the exact list and slot. Wait for a new admission. The windowless operator selects at startup. |
| `camp` | yes | yes | Inspect camp evidence. A timeout or disconnect alone leaves logout unconfirmed. |
| `target` | click | name | Verify the selected actor again. A name match does not prove a visible click. |
| `say` | yes | yes | Use a second character to check nearby speech. No local result guarantees delivery. |
| `move` | yes | opt-in, dry static terrain | Compare received positions after a bounded input. Check for blocked travel. |
| `face` | yes | opt-in, dry static terrain | Verify the resulting heading. It may already match. |
| `approach` | yes | no | Check distance to the same actor. Stop on replacement. |
| `group_invite` | yes | no | Check the membership change on both clients. |
| `group_accept` | yes | no | Require a matching invitation and verify the roster. |
| `wait_group` | yes | no | A cleared invitation can also mean expiry. |
| `attack_on` | yes | yes | Check the same selected actor and local attack intent. Neither confirms a hit. |
| `attack_off` | yes | yes | Inspect the local latch and any pending stop, even after a target clear. |
| `cast` | yes | no | Check the gem, selected actor and subsequent cast events. |
| `interrupt` | yes | no | Match the observed cast revision, then check the interruption. |

For [windowless movement](../ma-headless/README.md#optional-movement-on-dry-terrain),
start with `--eq-dir <installation> --allow-movement` and wait for `move` or `face` in
`session.capabilities`. Use a known static test area. Liquid regions, observed
doors and moving platforms preclude this mode. A move requires matching local
worker replies and a position or heading change. A turn to an already observed
heading can complete without sending movement. Check server effects
separately. After `stop`, wait for the same run to settle.

## Scenarios still needed

- Observe an action during a zone transfer, a disconnect and a new admission.
  Retire the old request. Never resubmit an uncertain transaction automatically.
- Move two characters around a wall, through a door and over a zone boundary.
  Check progress, actual support, water, moving platforms and recovery on both hosts.
- Test a party with a player taking over the visible character. Exercise leader
  changes, healing, interrupted casts, death, corpse recovery and loot distribution.
- Check a supply trip, skill training, crafting, bank access, a trade and a quest
  hand-in. Require separate authorization before irreversible item or currency changes.
- Treat GUI-only evidence separately. A working actor selection cannot prove a
  hit rectangle, window layout, tooltip or screenshot.

A script step is not automatically an agent tool. In particular, raw commands,
arbitrary scripts, credentials and administrative actions are outside this interface.
A passing offline replay says nothing about live server throughput.
