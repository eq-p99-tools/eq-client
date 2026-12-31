# Run a local combat policy

Use a private EQEmu test installation and a local numeric login address.
The agent and recorder both check the selected preset and set the SDK's
local-only connection rule before connecting. A public address, an
unresolved hostname or an unsupported protocol stops startup. No policy
runs in an ordinary client launch.

## Watch one character

Use an existing private preset and its matching installation. Keep account
details in the normal login flow. Pick a new path for each recording.

```text
eq-client --preset <private-preset> --eq-dir <installation> --policy heuristic --record-trajectories melee.eqtraj
```

The agent panel starts **Paused**. Select **Hold Camp Here** for the current
position or select an NPC and use **Engage Current Target**. With a party
member selected, **Follow Current Target** and **Assist Current Target** bind
the directive to that member. **Rest** requests recovery and **Idle** ends
pursuit. Changing the goal leaves the player in control.

Click **Arm / Handback** to start the policy. Arming cancels autorun and
`/follow`, even for **Idle**. To follow a party member under policy control,
select the member and use **Follow Current Target** before arming.
A real key, mouse button or
wheel event takes control back immediately, including a short press and
release between policy decisions. Hover alone leaves the policy in control.
A late reply cannot move the character or submit an action from the old
control period. Commands already sent can still settle. Releasing a key
does not hand back control. Click **Arm / Handback** again to resume on a
fresh observation.

For a graphical IPC test, set `RUST_LOG=info,eq_agent_control=debug` for
the client process. Look in the client log for `Agent request` with its
tick and epoch, then `Agent takeover` with the new epoch. Match these to
`tick`, `request_epoch` and `current_epoch` on `Agent reply rejected`.
`Agent handback` marks the fresh observation that returns control.

Only `reason="taken_over"` proves that takeover stopped an otherwise
timely reply. The client measures request age at the receive poll. A
first reply past 80 ms (`elapsed_us` above 80000) counts as `expired`
even after takeover. A newer request that superseded a pending one gives
`replaced`, and a repeat of an answer already seen gives `duplicate`.
The trace keeps identifiers and send times for the last 64 requests.
Leave the debug filter off for normal play.

For an unattended local test, add `--policy-autostart` and choose an initial
goal. Without a goal the policy starts at `idle`. For manual demonstrations
omit `--policy` and use `--record-trajectories` alone. Policy and recording
launches reject `--script` and `--script-control`. You can still open the
workbench with `--script-editor` to read and edit scripts. Running scripts
from the workbench or a hotbutton requires a separate launch. Walking to
a spot on the map also runs a script and is unavailable in these modes.

If a decision needs missing information, the panel shows the reason.
The log records a change of reason without repeating it on every tick.
Check chat for a failed session start or a stopped recording, including
when recording a manual demonstration without the policy panel. After
logging out, choose a new recording path for the next session. An existing
file is never overwritten.

## Choose a goal

Use `--goal` followed by one of these values. Coordinates and distances use
EQ world units. A role is `solo`, `main-tank` or `melee-dps`.

| Value | Behavior |
| --- | --- |
| `idle` | Release the current objective |
| `hold-camp:x,y,z,radius,role` | Stay near a fixed center and look for eligible opponents |
| `assist:name,role` | Assist a uniquely identified member of the current group |
| `follow:name,distance` | Follow a group member at the chosen distance |
| `move-to:x,y,z,stop_radius` | Approach a point in the current zone |

Use at least 3 EQ units for the `move-to` stop radius, the `hold-camp`
radius and the `follow` distance. A running character coasts after
releasing movement and can overshoot a smaller circle.

Before first contact, ten seconds of trying to reach a selected opponent
without gaining half a unit removes its goal authorization for 60 seconds.
Progress uses the remaining route on detours and direct distance otherwise.
An apparent arrival without a hit still counts. Idle time and pending route
searches do not count. A swing at any party member cancels the exclusion.

Named goals wait for a unique, living member in the current zone. A new
spawn replaces the old binding only after a fresh roster check. Check the
roster if the panel stays on **Waiting for group**. If the panel says
**Assist needs /assist off**, type `/assist off` in chat and use **Arm /
Handback**. This lets the policy check the assisted target before attacking.
Goals chosen by clicking a target expire when the character reenters the
world. Camp and movement coordinates expire on a change of zone.

With an assist goal and no eligible opponent, the heuristic checks again
three seconds after the last answer or timeout. A visible hit by the
member on a new opponent can prompt an earlier check. The helper stays
put until it has an eligible opponent.

When several opponents attack the group, a free damage dealer checks
whom the member is fighting before it picks one. A confirmed assist
comes after a runner and before ordinary choices. The answer expires
when the target dies, disappears, loses permission or is replaced.
Without an answer the helper uses the normal ranking and tie rule.

The heuristic monk prefers the highest-level trained strike that is
ready. Kick gives way to Round Kick at level 5, Tiger Claw at 10,
Eagle Strike at 20, Dragon Punch (Tail Rake for Iksar) at 25 and Flying
Kick at 30. All choices respect the client's recovery timers.

For a camp or movement point the driver checks horizontal distance
and height above or below the destination floor separately. Both must
be within the requested radius. The heuristic sees standing positions
without a floor measurement, so it allows about six extra units in
height. Camp target selection still uses three-dimensional distance.

Both hosts plan detours in the background using the zone and its current
doors. The character waits for a route and checks each leg before moving.
Actual steps still use the character's body. A frame longer than 250 ms
releases steering. A fresh decision for the same destination can resume
the pending search. A nearby target behind a wall still needs a clear
line of sight, and a point on another floor still needs a way up or down.
The search allows small differences in floor height on slopes.

After a failed detour, the driver waits half a second before searching
again. Consecutive failures double the wait up to 16 seconds. A direct
path, a new goal or a target moving more than 1.5 units clears the wait.
Failed routes report a reason at most once every 30 seconds per character.

For camp goals, use
`--camp-max-con`, `--camp-allow-neutral`, `--camp-allow-name` or
`--camp-exclude-name` to restrict target choice. An exclusion takes
precedence over an inclusion. Automatic recovery defaults to resting
below 50% health when safe and resuming at 90%. Set `--rest-below` and
`--rest-until` to change these thresholds. In `ma-headless` the built-in
rules apply the same thresholds to the mana of a class that has it, and
resume once both are back. Mana that hasn't changed for 30 seconds counts
as full, unless it is below a quarter of the calculated maximum.

With a camp plan, the headless host can tag one planned opponent with
a throwing weapon or a bow. The host handles aiming and firing between
episodes for the puller alone. A v1 policy receives no requests during
that interval because its actions cannot describe a ranged attack.

An actor can still be alive at 0% health. Observations keep that value
in `hp_pct`. Only a corpse has `Dead` posture among nearby actors and
targets. An attacker at 0% still interrupts rest and delays camp. A group
member at 0% can still be followed or assisted until the member dies or
leaves.

## Connect a model or run a group

For a local model, replace `--policy heuristic` with
`--policy ipc://127.0.0.1:5000`. Only loopback inference is supported.
The inference service receives live observations. Treat it as trusted
local software. Recording redaction covers files and does not filter the
live observation needed for gameplay.

The graphical client simulates movement every frame. The
[windowless runner](../apps/ma-headless/README.md) simulates movement at
20 Hz and combines decisions for all eligible sessions into one batch
at 10 Hz. Each character has its own command queue, observations, motion
and pending actions. Zone geometry is shared. Choose a separate recording
file for each process.

Replies have an 80 ms deadline. A missed decision never repeats a combat
or social action. Movement expires independently after 300 ms without a
valid decision. A dropped connection clears pending input. Reconnecting
starts a new episode. By default the game connection stays open.
`--disconnect-camp-secs` opts into requesting camp during a prolonged outage.

## Read the recording

The [wire fixtures](../crates/eq-client-agent/fixtures/v1/README.md) and
[trajectory contract](agent-architecture-spec.md#eqtraj-file-layout)
describe the `EQTRJ001` header, MessagePack frames and reset flags. Each
frame pairs an opening observation with the following interval's input and
measured movement. A later outcome carries its original tick number. A
takeover stays in the episode. Handback resets the policy's recurrent state.

Player names and chat text are stripped by default. Use `--record-debug-text`
only for private diagnostics. Keep all recordings outside source control.
The simulation queues up to 4,096 intervals, with 128 MiB for their
owned allocations in addition to the fixed channel slots. Ten seconds at
32 slots and 10 Hz needs 3,200 intervals. Unusually large observations can
hit the byte limit first. When full, the writer drops only the intervals
that do not fit, then resumes without blocking play. A write failure, file
size limit or more than 4,096 distinct gaps ends capture.
Choose a fresh path for each
run. Both hosts reserve the recording name and refuse to start if a report
already exists beside it.

When the writer finishes, it publishes a JSON report beside the recording.
For `run.eqtraj`, look for `run.eqtraj.report.json`. Keep the two files together.
The writer syncs a temporary file in the same directory before publishing it
without replacing an existing file.

Check the report before using a file for [training](agent-training-spec.md).
Compare `bytes` (header and complete records) with the file size and `frames`
with the decoded frame count. The third unsigned count, `lost`, includes
rejected submissions. The `error` field is null or a short error code.
Headless runs report missing terminal observations separately in the run log.

The optional `gaps` array lists queue losses across the whole file.
For example, `[{"after_frames":3200,"lost":7}]` means that seven intervals
are absent after the first 3,200 complete records. Start a new segment
for **every** slot before reading record 3,200 (zero-based). Never pair
observations or carry recurrent state across the boundary. The offset
counts written records only. Zero and the end of the file are valid.
For a recovered overflow, `error` is null and `lost` is the sum of the
positive gap counts. The headless host still reports an incomplete run.
Use a gap-aware trainer and verify strictly increasing offsets, counts
and file size before using the segments. Reject inconsistent gap data.

A missing report can mean the run was interrupted. A worker crash can leave
both counts at zero even when frames reached disk. A failed write can leave
a partial frame after the reported bytes. If the report is missing, the
counts disagree, or the writer reports an error or unexplained loss,
warn and read only complete frames. Discard the last episode of each
session. Always honor known gap boundaries in earlier episodes.

### Target ties

Version 1 keeps a permitted current target at the best combat rank.
Versions 2 and 3 make one exception for the main tank after protecting the group.
Helpers still keep fighting even if the tank switches to another opponent
of the same rank.

The tank remembers each other member's last melee swing, including a miss,
for five seconds. Protecting other members still comes first. The tank
cannot regroup while another member is under attack, within two seconds of
a hit on another member or while a helper fights the tank's current target.
Otherwise it can join a helper fighting a living, permitted opponent
of the same rank with more than five percentage points less health. Both
health values must be known. Among qualifying opponents use steps 2–4
below. Losing sight of an opponent or starting a new session clears the
corresponding history.

Version 2 counts damage from a shield on a helper's own swing as a hit.
Version 3 excludes only `CombatHit` events marked `is_damage_shield: true`
from the two-second wait. A melee hit or damaging spell still restarts it.
The damage and both actor IDs remain available for replay.

New recording reports carry observation revision 5 and target tie rule 3,
even if no shield returned damage. The trainer reads the rule from each
report. Trainers that support only rules 1 and 2 reject rule 3.

For a new target, start with eligible opponents at the best rank.
Prefer the assisted member's opponent. The helper uses the last melee
swing it saw from that member, including a miss. Without a swing it
uses an attacker whose victim is the member. Neither observation
authorizes an attack by itself.

If that leaves a choice, apply each step to the remaining opponents.

1. If any are in melee reach, keep only those in reach.
2. If any health values are known, keep only known values within
   5 percentage points of the lowest.
3. Keep opponents within 2 units of the nearest remaining opponent.
4. Choose the lowest spawn ID. All opponents left before this step
   count as equal for grading and training.
