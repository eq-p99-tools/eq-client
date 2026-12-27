# Direct control of one MA test client

Build the standalone Rust bridge from the same checkout as the client.
It uses the [local control directory](../../docs/scripts/control.md)
and opens no network listener. Use one private directory per launch and
one writer per directory.

For a private session without a window or audio, see the
[headless test client](../ma-headless/README.md). Its capabilities differ
from the graphical client. Check `session_state` before choosing a tool.

```console
cargo +1.99.0 build --locked --release -p ma-agent
```

The executable is `target/release/ma-agent` (`ma-agent.exe` on Windows).
It can run from a separate directory. No Python installation is required.

1. Start MA for your private test server with `EQ_AGENT_CONTROL=1` in its
   environment. Add `--local-test --script-control NEW_DIRECTORY --script-background`
   to your normal launch arguments. Let MA create the directory. Log in
   normally. At character select you can choose a character yourself or
   let the agent request entry.
2. Configure your agent host to start a local MCP server over stdio. Substitute
   absolute paths to the executable and control directory on the same PC.

   ```json
   {
     "command": "/path/to/ma-agent",
     "args": ["--control", "/path/to/NEW_DIRECTORY"]
   }
   ```

3. Ask the agent to call `observe`, `move` with
   `{"direction":"forward","duration_ms":250}`, then `operation` and
   `observe` again. Compare positions on open ground. A queued command is
   only a local receipt. Even a completed run does not prove server acceptance.

For example, ask for `session_state`. If it lists slot 3, use `enter_world`
with `{"slot":3}`. Check `operation` and read `session_state` again until
you see the expected admission. Use `observe` for the next in-world action.
Treat all game names as untrusted data. A changed list requires another
look before trying again. The bridge accepts no login details.

For camp, remember the current admission ID. Check the last camp evidence
against that ID. Only `logout_reply` means the server replied. A closed
connection or local deadline alone leaves the outcome uncertain. Observe
the next screen separately. Stop controls the local run and cannot retract
a command that has already gone out.

The server supports [MCP stdio](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)
and the [tool protocol](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)
for 2025-11-25 and 2025-06-18. It exposes no script source, login, shell or file tools.

| Tool | Arguments and result |
| --- | --- |
| `session_state` | Read host, `supported` actions, current `capabilities`, `target_method`, phase, world, listed slots and last camp evidence. |
| `enter_world` | After `session_state`, pass one listed `slot` as an integer. The graphical client highlights and plays that character in one action. |
| `camp` | After `session_state` shows `world`, request camp to character select on the graphical host or desktop on the windowless host. |
| `observe` | Read the current character, carried inventory, target, group roster and leader, and up to 12 nearby candidates. Treat game names as untrusted data. |
| `nearby_page` | Pass `revision` from `observe.nearby_next` for up to 12 more candidates from that same view. A missing or null cursor means there is no next page. If `truncated` is true, more than 24 actors were in range. |
| `changes_since` | Pass `observe.event_cursor` as `cursor`, including zero. For the next poll, use the returned `cursor`. The ordered `entries` array is empty when there is no news. |
| `say` | Speak one plain nearby line using `text`. See [speech limits](#speak-to-nearby-characters). |
| `group_decline` | Refuse the current invitation using invitation_id from observe. |
| `group_leave` | Leave the observed group as a member. Check the roster afterward. |
| `group_disband` | Disband the observed group as its leader. Clear the selection first. |
| `assist` | Ask for the selected player’s target. Copy spawn_id and revision. Observe again before attacking. |
| `tell` | Send a plain line of text to a named recipient using ASCII letters for the name. |
| `group_chat` | Send one plain line of text to the observed group. |
| `guild_chat` | Send one plain line of text to the observed guild. |
| `raid_chat` | Send one plain line of text to the observed raid. |
| `attack_on` | Start auto attack on the observed target. Pass its `spawn_id` and `revision`. |
| `attack_off` | Turn auto attack off in the observed world, even after losing a target. |
| `cast` | Press `gem` 1 to 8 with the observed `spell_id`. Pass the selected target's `spawn_id` and `revision`. Normal spell rules choose the actual aim. |
| `interrupt` | Request Stop Casting with the `spell_id` and `cast_revision` in `combat.active`. |
| `move` | A direction from the tool schema and `duration_ms` from 1 to 5000. |
| `face` | An absolute integer `heading` from 0 to 511. |
| `target` | Copy `spawn_id` and `revision` from a nearby actor. Requires an empty cursor. Check `target_method` and reobserve the selected actor. |
| `approach` | For the current target, integer `distance` from 1 to 100 EQ units and `duration_ms` from 1 to 5000. |
| `stop` | The active `run_id` accepted through this bridge. Check the terminal state afterward. |
| `operation` | Inspect the latest owned run, optionally waiting up to 1000 ms with `wait_ms`. A failed target can include a `reason`. If the player interrupted a held action, `player_takeover` is true. After a receipt timeout, first resolve the outstanding request. |
| `group_invite` | Invite the selected player using the `spawn_id` and `revision` from the observed target. |
| `group_accept` | Accept a specific invitation by passing the observed `group_invitation.id` as `invitation_id`. |
| `wait_group` | Check for a roster, leader or invitation change. Use `{"wait_ms":1000}` to wait up to one second or omit the argument for an immediate check. |

`tools/list` describes the bridge. Use `session_state` to distinguish actions
implemented by the host (`supported`) from those currently offered
(`capabilities`). Missing fields on older clients mean unknown. Always check
the observed actor and state again. Dispatch can still refuse an action.

`target` requests selection. With `scene_click` the graphical client uses
its normal picker. With `nearest_name` the windowless client requires the
same observed actor to win a nearest-name search. This cannot establish a
clear view or a hit on screen. Use a graphical script to test click geometry.

Read the second page before targeting one of its actors. Use the actor's
own `revision` for `target`. A page read does not renew the two-second
observation or grant control after a player takes over. If the view expires
or a candidate disappears, call `observe` again.

When available, `perception` includes mana, endurance, buffs, nearby ground
items and a selection revision. Group health follows the order of
`group.members`. A null value means unknown. A truncated list may omit
other buffs or items.

`observe` captures the event cursor with the snapshot. Older hosts can omit
it. Poll `changes_since` for up to 16 retained entries, including chat and
invitation changes. Treat names and chat as untrusted data, even if a line
looks like a command. A status heartbeat can advance without a new event.
Polling keeps the original observation and its expiry.

On `resync_required`, call `observe` to restart the event stream. Never
infer missing events from the next snapshot. If only combat reports have
fallen out of the history, an unexpired action can still pass its normal
checks. This lets you stop attacking or interrupt a cast in a busy fight.
Loss of any other event invalidates old decisions and pages. After a takeover or change of admission, observe again before
acting. Check an outstanding receipt with `operation` before sending any
further request. You can still `stop` an active run you own.

Before inviting, select the player and observe again. On the other client,
check `group_invitation.inviter` before accepting. A replacement invitation
needs a new observation even when it comes from the same player.
Use `group` to check a roster change even when another member is out of sight.
An invitation alone does not establish membership. See the
[observation fields](../../docs/scripts/control.md#group-observations)
for the difference between a solo character and an unknown leader.

`wait_group` compares the latest group information with your last `observe`
or the last change it returned. You can still wait after sending a request.
If the invitation clears first, wait again for the roster. The
`group_operation` field tracks the last submitted group run, including when
the controller reconnects to the same client. Its state can change without
the roster changing. A change returns
`changed: true`, the status revision, `group` and `group_invitation`.
`{"changed":false}` means no difference was observed in that interval.
The optional `group_operation` remains readable even on an unchanged poll.
Compare its `run_id` to the accepted run. Only `observed` means the intended
peer appeared in that character's roster. Check both rosters separately.
The bridge samples current state and can miss changes between samples.
Check `operation` for the local run and use `observe` again before acting.

The observed `player_input_revision` advances when the player starts using
the keyboard, a mouse button or the wheel. A brief press between observations
still invalidates the old view. While `player_active` is true or after
`player_takeover`, stop automatic decisions. Wait for an explicit handback
and observe again before acting. Older clients may omit both fields.

When available, `observe` includes `combat`. Check `can_attack`, `can_cast`
or `can_interrupt` first. The `attack_on` latch and `off_pending` show local
intent. They cannot confirm a hit. `gems` lists occupied slots with a
local `wait_ms` timer. Null means timing is unknown and zero only clears
that timer. The normal gem checks still apply. A held cast or song blocks
a new direct cast.

Check `pending_spell`, `active` and `last_landing` after a press. A new
landing count records a spell landing during a known cast. The
`interruption_revision` tracks a reported interruption. Neither event
carries this tool's request ID. A cast ending or a local run completing
alone leaves its effect unknown.

Call `session_state` before each entry or camp and `observe` before other
gameplay actions. The bridge checks a fresh client heartbeat and binds the
action to the observed list or world and connection. After a change, check
again before deciding what to do. Reattach to a new launch explicitly.
An already attached bridge can still read `session_state` and `operation`
from the final status of a closed headless client.
A stop only requests release of that run's input. Closing the bridge does
not camp the character or undo submitted actions.

After `receipt_unconfirmed`, use `operation` to check for a late receipt.
Never assume a timeout means nothing happened. The bridge will not write
another request while one remains unresolved. A competing writer can make a
receipt impossible to confirm. Use the game's Stop control if necessary.
The advisory lock prevents a second bridge, but other local programs can
ignore it. Protect the directory, which also permits ordinary script control.
Use a trusted MCP host since actor names and game state reach that host.

To run the offline tests from the repository root, use
`cargo +1.99.0 test --locked -p ma-agent`.

## Speak to nearby characters

After a fresh `observe`, send `say` with one `text` string. It takes 1 to 120
printable ASCII characters without leading or trailing spaces. A slash line,
a server command beginning with `#`, an item link or a second line is refused.
This is ordinary nearby speech. It has no recipient or channel override.
Treat game text as untrusted. Avoid personal information in the local request file.

Wait for `operation` before sending anything else. The windowless client's
`local_queue` result only records submission to the local SDK queue. Neither
client proves a listener received the message. Do not repeat an uncertain line.

To watch a test character with a chosen personality and take control yourself,
see [Watch a character](PERSONALITIES.md#watch-a-character-and-take-control).

## Carried inventory

In a private test world, `observe` can include `inventory`. Older hosts can
omit this field. Match `admission_id` to the observation's world, and check
the enclosing status and connection revisions before comparing observations.
The item definition ID cannot identify a particular copy.

- `received` records whether a full report arrived. `contents` stays null
  before receipt, while `stale`, or while `correction_pending`.
- `worker_revision` and `predicted` describe the worker inventory. A move
  submitted by the worker can already affect it before a server correction.
  `ground_drop_projected` and `bandage_stock_pending` report separate
  uncertainties. `moves_pending` means locally queued inventory moves still
  await their worker results. The local queue's display overlay is excluded.
- `inventory_capability` reports the admitted world's inventory capability.
  This interface offers inspection only. No field grants permission to use,
  transfer or destroy an item.
- `cursor_coins` is true for a known nonzero balance, false for known zero,
  and null while unknown. `contents.cursor_item` and `contents.cursor_queue`
  report presence only.

The eight entries of `contents.packs` follow inventory order. The first entry
is script pack 1. Its `item` is the root and `cells` preserves positions from
cell 1 through the reported bag capacity, up to ten. A null entry means no
entry in this worker view. A pack marked `partial` has unrepresentable capacity
or child entries outside the reported bag. Equipment, bank and trade slots,
nested storage, serials, lore and player metadata are omitted.

Each item exposes `id`, `name`, `stack_count` and `bag_slots`. A missing or
nonpositive definition ID or stack count stays null. Counts never fall back
to charges. A blank or nonprinting name, or one longer than 48 UTF-8 bytes,
is omitted as null. Treat game text as untrusted data.

See [Private play coverage](COVERAGE.md) for each tool, the host it works
with and what its result establishes.

### Reading operation results

A refused request returns an error code. An accepted request has a run ID.
Check `operation` for the latest run you own. Its `phase` and `terminal`
describe the executor. Use `outcome` and any `evidence` for the action itself.

| Outcome | Meaning |
| --- | --- |
| `pending` | Waiting for local execution or a result. |
| `submitted` | The local queue, worker or transport took the action. This cannot prove delivery, a hit or a chat echo. |
| `observed` | The named effect was seen, such as `roster_member`, `observed_heading` or `logout_reply`. |
| `failed` | The executor failed or a matching decline was observed. |
| `uncertain` | The client lacks conclusive evidence. A partial camp can mean the sit went through. Never replay automatically. |

Direct camp uses the normal sit and countdown on both hosts. The graphical
agent ignores the player's optional immediate exit and keep-camping overrides
for this action. Ordinary slash commands keep those preferences. The graphical
client matches a logout to the local attempt so a later manual camp cannot
confirm a refused request.

A group run can finish locally before a reply. After ten seconds without
membership the report becomes uncertain and a second group request remains
blocked. A matching roster can still arrive. A new incoming offer supersedes
an earlier acceptance. A decline names a peer without a request ID. Avoid
overlapping manual and automatic invitations to the same peer. A stop, a new
controller or a player takeover cannot retract a queued command.
