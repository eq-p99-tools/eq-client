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

## Try one memorized spell

On private EQEmu, use `ma-headless --eq-dir <directory> --cast-gem 2@self --seconds 30`
to press the second gem once on entry. For a single target already in the
zone, replace `self` with its numeric spawn ID. Choose the gem and target
before launching. This check accepts one session and refuses policies, goals
and trajectory recording. It makes no healing decisions and never retries.

The slot logs one result. A refusal names its source (local checks, session
or server). Only a matching successful spell action counts as landed.
`NoEffect` means that the cast went through but the target resisted it or
it did not take hold. The mana may be spent and the target angry.
A begin starts the server's cast clock. Without a begin the installed cast
time applies. Allow five extra seconds for the answer. Unknown messages and
gem refreshes alone leave the cast waiting until timeout.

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
from a watched client. Slot 1 invites each visible agent or planned person
up to three times, 30 seconds apart, until they appear in its group window.
An ungrouped follower can accept a new offer from the leader if the first
answer was lost. It answers each offer at most once. Standard error reports
offers, acceptances and joins by slot or person number. No automatic disband
occurs.

Without planned people, setup allows two minutes after admission. All headless slots must see the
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

### Hold a shared camp from a plan

Use `--camp-plan FILE` with `--group` on local EQEmu. Copy the
[example JSON](examples/camp.json) and replace the made-up coordinates
and spawn names before running it.

```console
ma-headless --eq-dir <installation> --sessions 3 --group --policy heuristic --camp-plan camp.json
```

Use a zone short name and finite world coordinates in `[x, y, z]` order.
When a zone lacks a creature's model, the host uses the same Human
stand-in as the renderer. If the client has no model name for the race,
the renderer shows a marker and the host uses the Human stand-in for
collision measurements. Invisible markers and carriers stay excluded.
A loading model waits for its own measurements.

The anchor radius must be at least 3 units. List one role per slot in
order, with one `puller` and one to four `melee-dps`. Give one agent
`main-tank` unless a person will tank.
Slot 1 still forms the group. The plan supplies all goals, so omit
`--goal`, `--session-goal` and `--group-leader`. Camp filters and rest
thresholds still apply.

To invite people, add a `players` array to the private plan. List any
required names again in `essential_players`. Names are case insensitive
and must be distinct across agents and people. Six fit in total. Give
only agents sessions and roles. Keep the file private. Logs identify
people by plan order (person 1, person 2, and so on). Recordings omit
names and chat even with `--record-debug-text`.

For a person to tank, set `tank_player` to a name in both lists and
leave `main-tank` out of the agent roles. Helpers recognize the tank in
their own group window and assist on observed blows as for an agent.
The puller needs to see the tank in camp with known health at or above
the rest threshold. Losing the tank cancels an approach before the tag.
If a shot is already in flight, the puller waits out the original two
seconds for confirmation. A confirmed tag still gets an incoming call
and a trip home. Nobody replaces the tank.

For a creature suspended above its usual footing the puller tries the first
surface below the sighting. Route and progress checks still apply. This
doesn't change the height check for a camp or a fixed waypoint.

When a pull is withdrawn, the puller's log gives the slot, numeric target,
stage (`out`, `tag` or `home`) and reason. For example, `unsupported height`
means the destination had no usable support before route search. A stalled
walk reports `no progress`. A normal handoff produces no withdrawal line.

A person can also heal or pull. Set `healer_player` or `puller_player`
to a distinct name in both lists. Leave the corresponding agent role
out of `roles`. Nobody replaces a person who dies or leaves.

- A player healer can sit. Before the tag the agent puller needs to
  see them alive in camp with known health at or above the rest limit.
  After rejoining they must say `ready`. After three idle minutes the
  puller checks readiness as for a player tank.
- Before leaving for a hard spawn or a group of at least three visible
  creatures within 30 units (including the target), the puller needs
  `ready` from the healer in the last two minutes. Once that answer expires, the
  puller asks again when it needs the check. Unanswered questions
  repeat at most once every five minutes. `yes`, `yep`, `y` and
  `rdy` also answer the puller's question.
- If a planned healer dies or leaves, the retreat health threshold
  rises from 30% to 50%. The attacker count and two-death rule still
  apply. The group defends itself even during a mana break.
- A player puller chooses the pull. Their group `inc` or `inc <name>`
  puts members on watch without choosing an opponent. Normal rest
  resumes after the fight. The call expires after 95 seconds at most.
  Neither silence nor standing still releases an attacker outside camp.
  The tank responds when the creature arrives or strikes the puller
  inside the circle, even from just outside it.
- Members go to the puller on `help` in group chat or below 30% health
  within 150 units of camp. They stay until the puller reaches 60% health,
  comes home or leaves that area. Once health reaches 30%, the puller's
  `inc` or `ready` also ends the rescue, as does a minute without falling
  below 30% again. On reaching a caller, each member stays
  with them for up to ten seconds to see an attacker strike. The call
  ends when that member can fight the attacker, when the puller returns
  to camp, dies or leaves, or 60 seconds after the call, whichever comes first.
  They adjust their route when the puller moves more than five units.
  They never start another pull themselves. An agent healer can heal
  out there and stays with the puller until the group's fight outside
  camp is over.

An essential person can type `afk` or `brb` in group chat to hold new
pulls. Type `back` or `ready` to resume. Moving, standing up or a swing
resumes too, once the person has been still for ten seconds since the
call. Sitting down does not. Leaving the group clears the hold. Going out of sight preserves it.
These phrases take a whole line. After a camp fight with no
observed swing from the person tanking, or after three minutes without
movement, a swing, a posture change or group speech before a pull, the
puller asks `ready?`. It waits for that person's reply or action and
can repeat an unanswered question every three minutes. While the question
is open the tank can also answer with `yes`, `yep`, `y` or `rdy` on a line
by itself. A fresh quiet fight can prompt a new question immediately
after an answer. This check is separate from a mana check.

With people, setup allows five minutes after admission. Each agent must
see the leader, all other agents and all essential people in its group
window and in the zone. Allow 30 seconds to answer the last offer.
After 90 seconds an unseen optional person can be skipped. An absent
essential person prevents the start. A full group can start without
waiting for optional people. No other names are invited.

A person leaving during play does not end the run. Only an essential
absence holds new pulls. Someone who disappears and returns outside
the group gets one fresh offer once slot 1 has confirmed its own
leadership and the person's absence from the roster. During setup
(even after all three offers) or after leaving in sight, a visible
person can ask slot 1 by tell with the entire message `inv` or `invite`.

Bind every character in the camp's zone before starting. A living member
in another zone logs out separately. A missing tank prevents new pulls.
The others can continue without a departed damage dealer.

At the start an agent tank says "tanking" and the puller says "pulling" in
group chat. After a death the tank says "tanking" once on returning to
the group so the others know the tank is back. If the agent puller dies,
the next living melee member says "pulling" and takes over.
The configured puller comes first, followed
by the agent tank and melee damage dealers in slot order. A tank who pulls
still tanks back at camp. The healer stays on healing duty.

Each member uses its own group window and observed deaths. Losing sight
of the puller alone does not transfer the job. If two members volunteer,
the later one steps down when it hears "pulling" from an earlier member.
A question like "pulling?" does not count. Once the group is back
together and quiet at camp, the original order applies again. After a
death, agents wait for visible agents and essential players to return to
camp. Other players can stay away and still say "wait" to hold the next
pull.

After a death in the camp zone, each agent follows its walking route
from bind toward the camp centre. It stops to watch with `watch_distance`
units left on that route (default 100, minimum 80), or where it wakes
if already closer. Detours count. The agent can defend itself on the way
and while waiting. Waking in another zone ends its part in the plan.

At the watching spot the agent goes on if two other living members are
fighting at camp, or after five quiet seconds with a survivor there. A
fight elsewhere isn't quiet, but it doesn't send anyone to camp. A visible
swing or hit, a falling group health bar or a hostile creature in melee
reach counts as fighting. Several attackers on one member count once.
An enemy inside the camp circle or unknown health at camp prevents a
quiet return. A moving enemy's last position report limits how much
quiet time the agent can verify.

Otherwise, the returning members gather at the watching spot and go
together even if one survivor is still fighting. Anyone seen alive at
camp with known health is already accounted for. Outside camp, an
agent recognizes a survivor by name, positive health and the same
spawn number it saw before its own death. A known death, zero health
or a return call rules out that shortcut. A death can go unseen while
the zone loads, so a changed or missing number means waiting for that
companion at the spot or back at camp. Unknown health at camp also
means waiting.
Each returning agent says `ready to return` on arrival without waiting
for anyone else to speak. A living companion counts as gathered if the
agent heard that call in the companion's current life or saw them on the
same level within 15 units of its stopping point or current position.
A sighting on the agent's own walk there counts too, so the last one to
arrive follows companions who have already left.
This covers lost calls and players who never speak. Mana and pull holds
stay separate.

After more than 15 seconds at the spot, `waiting_at_watch` reports what
is missing and logs again only when that changes. `Slot` and
`EssentialPlayer` are one-based positions in the plan. `LiveMember`
means no live binding, `PlaceAndLine` means neither a nearby sighting
nor an arrival call, and `OwnLine` means the agent has yet to send its
own call. An empty list ends the wait.

Each agent sets one limit for the whole return, `longest_wait_secs`
(default 180) from the last death it observed.
At that limit it logs `reason=longest_wait` and goes even if the fight
still looks lost. Its own stun still prevents movement. Once it goes,
it does not stop for a second check. The next pull still requires reunion.

Before walking out, the puller must see the tank and essential members
inside the camp circle. It waits while any of them are visibly low on
health. A seated agent holds the pull unless its visible class uses
mana. People may also sit between pulls. The puller learns of low
mana through group chat. Each member still checks its own readiness.

After setup, everyone holds the anchor. The puller acts as melee damage
at camp. Pick a clear staging spot. Members can still pursue attackers
outside the circle.

While the tank lives, the others leave a creature in the circle alone until
it has exchanged blows with the group, so only the tank and the pull start
fights. If the tank is dead, they can start one themselves.

When the tank dies, agent Warriors can Taunt attackers off other members
right away. Help continues after a respawn outside camp until the tank
returns. If a living tank in camp has not swung for eight seconds
while the group is under attack there, Warriors give the same help.
A swing, even a miss, ends that help immediately. Each helper uses its
own view, assigning one Warrior per attacker in plan order, starting
with the lowest-health victim. The Warrior must have at least 30%
health. Warriors already holding attackers keep them and receive no new
assignment. Usual Taunt range, skill and cooldown checks apply. This works
with either kind of tank and does not change the pull rules.

Once a fight ends, each member outside the circle walks back to the anchor
before resting. If an identified NPC attacks a member on the way, the
group resumes its combat roles and can pursue the attacker if it flees.
Members still outside the circle return once the fight ends. Damage
from an unknown source alone cannot trigger this switch. Phase changes
preserve the 60-second exclusion of unreachable targets.
The return ends within one third of the camp radius (at least 3 units)
of the anchor. If a member is already inside the full circle and cannot
gain half a unit toward the anchor in five quiet seconds, it can stop
there too. Each member then resumes its assigned role and uses the
configured health thresholds for rest. Healthy Warriors can stay standing.
A push starts another return only if it takes the member outside the
full circle.

For returns, pull readiness and regrouping after a death, measure the
horizontal distance to the anchor. Check height separately against the
radius plus the walker's allowance for standing above the floor. When
checking another member, allow two extra units on both limits for rounding
and delayed updates. Combat and target selection keep their 3D ranges.

The puller checks its own rest, combat and position, and waits if it
sees a group member under attack. It uses the group window and chat
to check support. A helper's private goal, connection and rest settings
cannot block departure. The puller picks the nearest visible NPC matching
a planned name and spawn area outside camp. It checks every visible candidate
before the policy's nearby list is limited to 24 actors. The policy and
recording still receive the same limited list. A fresh sighting after a fight
can include a creature that appeared during the fight. A kill never rules
out a visible replacement or a second creature in the same area.

With an equipped throwing weapon or a bow and arrows,
the puller approaches until it has a clear shot in range. It turns to the
opponent, waits for the selection and checks the camp restrictions before
firing once. After its own melee swing it waits one primary weapon
delay (3.5 seconds unarmed) on its local clock. A send receipt alone
does not start the return or the "inc" call. The puller waits up to
two seconds for fewer matching projectiles, a hit or miss against the
chosen target, or that target running at least two units closer to the
firing point. One that wanders closer at its walk doesn't count. After silence or a refusal the puller walks up instead. A lost shot
does not put the creature on the 60-second skip list. An opponent that leaves range or sight
is aimed at again after three seconds at the earliest.
Without usable equipment, or inside the 30-unit horizontal minimum, it
walks up for one melee swing. The walker aims for the floor near the
creature's feet, keeping the reported position for target selection. If the creature dies, disappears or someone
else engages it first, the puller gives up the tag. The first confirmed shot
or melee swing starts the return even if the attack misses.
An extra attacker can also bring the
puller home early. A tag that draws no response for ten seconds ends
the pull. The group waits ten seconds before trying another pull.
If the outward walk fails or stalls, the tag fails, or nothing follows,
the puller skips that particular creature for 60 seconds and tries the
next nearest eligible one. It also skips targets already deferred by
the pursuit rule. Successful pulls and low-health retreats add no delay
for that creature. These pull choices never prevent self-defense.

The v1 recording ends the puller's episode before aiming and starts a
new one on return or when walking resumes. Other members keep recording
while the puller selects, considers and fires.

The five-second progress check follows the planned route around obstacles
and uses direct distance when there is no route. On a tagged return the
puller's own check pauses while stunned, preserving time already spent
walking. The health and 60-second limits still apply during a stun.
Feign Death pauses all three checks as described below. Ordinary returns still
defend against attackers. With a tag, the puller keeps walking home while
the others wait for the opponent to reach camp. The tank goes first.
Each helper watches the tank through its own roster. It starts assisting
on a tank swing (including a miss), when it sees the attacker fighting
the tank or hitting the helper, or after four seconds of seeing the fight
inside camp. In a wide camp, damage messages may be out of range. If the
tank is in camp and more than 45 units from the helper, a drop in group
window health starts a four-second wait before asking for the tank's
target. At closer range, lingering poison alone should not interrupt
rest. The normal assist request expires after five seconds without
further evidence.
A helper can defend itself immediately.

At handover the tank uses Taunt when it is ready and the opponent is
in melee range and attacking a groupmate. A private target change on the
tank's screen does not change another member's goal. Helpers keep
assisting through visible switches at camp. They resume ordinary camp
defense when the tank disappears, the fight ends or the tank or opponent
moves more than 10 units beyond the circle.

A helper finishes the opponent it is fighting, even when another one
hits it, because the tank takes that one back. A fleeing opponent still
comes first.

Each character judges danger from its own roster and attacks. Retreat
requires a declared escape within range and an attacker. Two deaths
trigger it. So does
average health below 30% among the living (50% if the planned healer
is dead or absent) with at least two distinct
attackers per living member. Missing health counts as full. A death counts
until the group regathers safely. A single high-level attacker alone never
triggers a retreat.

Omit the optional escape to fight at camp. Replace old bare coordinates
with one of these shapes using points measured for your zone.

~~~json
{"kind":"guards","point":[8,-25,4]}
~~~

~~~json
{"kind":"zone-line","point":[12,40,4],"zone":"qeynos","gather":[1,2,4]}
~~~

Choose a post where the guards attack these enemies. For a zone line, put
the first point beyond the boundary and the gathering point just inside
the named destination. Both kinds accept an optional `max_distance` in
units, which defaults to 300. Arriving at the source coordinates alone
never counts as a transfer. After entering the named destination, each
survivor says "zoned" once in group chat. For a zone-line plan only,
a current group member can say "zoned", "across" or "im in" to call the
others across even beyond the distance limit. The listener must have seen
the speaker in this zone during the run and lost sight of them. Someone
who died counts again only after they are back in sight. A planned
agent can reach someone who missed "run". Other members can report a
crossing throughout the retreat and for the longer of 60 seconds from
the call or ten seconds after camp resumes. Stun time does not count
against the five seconds allowed without progress during an escape.
If time runs out during a transfer, the agent waits for the next ready
admission within the original shutdown deadline.
A member who had to stop and fight first waits for five quiet seconds
and enough rest. A missing spawn alone never signals a crossing.

At the gathering point, each survivor checks its own group window and
visible companions. It waits up to 15 seconds for missing roster entries,
late arrivals or silent members, then camps. A confirmed logout logs
"retreated". A member who dies and wakes in the camp zone ignores the old
"run" and defends itself on the way back. If it regroups at camp before
a crossing report, it can retreat with the group on a new call. If it is
still separated when it learns of a crossing, it logs out after any
current fight. A report from before its death or its own crossing counts too.

For a zone-line plan the host prepares the destination navigation map
before login, including both scale profiles when they differ. The first
build can take time. The disk cache keeps both profiles for the next run
and discards outdated maps when the zone or build settings change.
If the zone or map cannot load, the run stops before connecting.
Guard posts need no extra map.

All slots share one in-memory zone cache. It keeps the prepared escape
zone, each slot's current zone, pending destination and last reported
bind zone, plus the two most recently unused zones for quick returns.
Eviction cancels the zone's unfinished path map without waiting on the
frame loop. A cancelled build leaves no partial map on disk. The model
queue closes when its last user lets go. If old
workers are still finishing, the host can defer a new load to a later
frame while the other slots keep running.

Urgent group calls ("run", "zoned", "inc <name>" and "pull cancelled")
can follow another line immediately.
Repeating the same line waits ten seconds. Calls from current members match whole lines,
ignoring case and closing punctuation except question marks. "oom?" and
"mana check?" ask for a mana check. "run?" and "inc?" give no orders.

When a person asks "ready?" in group chat, each agent answers once.
It says "ready" only when it can start a pull and has enough mana if it
uses mana. Otherwise it says "low mana, hold pulls" or "not ready".
Urgent calls come first. Ordinary chat spacing still applies, so it checks
again at send time and drops unanswered questions after twelve seconds.
An agent's own "ready?" asks people and gets no automatic reply.

Without a reachable escape the call brings members to
the anchor. After reaching guards or failing to make half a unit of progress
for five seconds, members defend where they stand, including tank Taunt
and pursuit relative to that spot. Hurt members sit and rest there once
the fight ends. Each agent goes back to camp after five quiet seconds
once it has rested, no living agent or essential person it sees is low
on health and no agent it sees is still sitting. As before a pull, other
people don't hold the group up, and anyone can stay seated. Saying `wait`
in group chat pauses the next pull and still lets the group return to camp.

Recording reports now carry observation revision 4. Train revision 3
and revision 4 recordings separately. The v1 wire format is unchanged.

The plan also requires at least one spawn with a
position, positive radius and nonempty list of names.

## Breathing under water

With zone data loaded, each slot samples the character's head at the last
confirmed position. The window and headless clients use the same air counter,
including water breathing from race, equipment and active spells. Unknown
modifiers withhold a report. Only a session that requests client drowning
reports gets one, and the server remains responsible for HP changes.

For a route to camp, a chosen point or a group member, the agent can
plan a swim only with a swim grant and a known air supply. Each dive
must fit within half the remaining air at the slower granted swim speed.
A brief surface hop can hide the meter before the air has refilled.
Confirmed water breathing removes the time limit. A surface route that
keeps the head in air can use a known empty counter. If a route fails in
deep water, the agent aims up while looking for a way to a nearby bank.

A swimmer who reaches a leader or waypoint stays near it and strokes up
whenever the head goes under. Agents can sit in shallow water. They
defend themselves and the group against attackers in water but do not
swim after opponents.

At logout a submerged swimmer first tries to swim straight up. If the
confirmed height fails to rise by half a unit in two seconds, the slot
camps in place. A drifting swimmer waits for the outstanding movement
receipt, sends a stop at the confirmed position and waits for acceptance
before sitting and camping. A refused stop gets a fresh
attempt, up to three attempts in all. A fight still takes priority. Running
out of air during the countdown can interrupt camp without starting a fight.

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

### Measure built-in fighter decisions

With `--policy heuristic`, add `--decision-timings fighter.csv` to reserve a
new file. The default is off. Each actual built-in decision gets one row
with its slot, tick ID and nanoseconds from one monotonic run clock.

| Column | Measurement |
| --- | --- |
| `oldest_ns` | First event drained for this slot since its previous decision, empty if none. |
| `drained_ns` | Last event drained for this slot that supplied a world update. Reused until another arrives, empty before the first. |
| `decided_ns` | The policy chose a reply, before local validation or dispatch. |
| `queued_ns` | The last successful command enqueue during that dispatch, empty if none. |

`outcome` is `queued`, `refused`, `mixed` or `no_command`. The final two
columns count queue acceptances and refusals (full or disconnected).
Local validation may stop a command before the queue. Steering may
produce movement in a later frame. Neither produces an enqueue time for
that decision. The host's own commands, such as a healer's gem casts or
a ranged pull, have no row.

Updates arrive far more often than decisions, so `drained_ns` is usually
just before the decision and gives the shortest wait of any update.
`oldest_ns` gives the longest. The log stops at the host queue. It cannot
measure worker delay, a socket write or server acceptance.

There are no names, chat or command payloads. Up to 2,097,152 rows stay in
memory until shutdown. Overflow or a write error fails the run. A crash
can leave an empty file.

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

At the time limit, each slot closes its last normal recording interval
before responding to further events. The host excludes the finishing fight
and camp from training. The shared writer stops accepting frames when all
slots have finished recording. After shutdown, `<file>.report.json` lists
the IDs of any slots cut off by the clock in `time_limit_slots`. This adds
no terminal observation and leaves the v1 file format unchanged.
A brief disk stall can fill the recording queue. Once space returns,
recording resumes. The [close report](../../docs/agent-runtime.md#read-the-recording)
lists missing intervals in `gaps`. A run with lost intervals still exits
with an incomplete recording warning and nonzero status.

At the end of a run or a setup timeout, the built-in fighter handles
defense without asking the model or starting new pulls. The group stays
up while any member is under attack or has a pursuit that would prevent
rest. The usual chase limits and five-second attack window still apply.
After 90 seconds, the group stops pursuing and walks clear when safe.
An opponent still hitting the party is fought first. The timer never
restarts. Once quiet, each member stops moving before sitting to camp.

A hit while the party prepares to camp brings the helpers back to their
feet. The host waits for confirmation that the camp was interrupted and
the character is standing before resuming defense. It tries again when
the group is quiet. Before sitting, the host waits for the character to
wake up, for room to sit and for space in the command queue. These waits
share the original three-minute deadline. A missing capability, a partial
submission, an ambiguous abandonment or a rejected camp fails the slot.
A confirmed death before logout cancels the
old preparation. The host waits for a live admission at bind and tries
again within the original deadline, even after a second death. A logout
already sent is never repeated.

Each slot has three minutes from time up to fight, withdraw and start
to camp, however often it is interrupted. Each camp allows up to 60
seconds for the logout reply. A camp under way when the three minutes end
keeps the rest of its reply time, but an interruption then fails the
slot. The host logs blocked commands and their reasons, attempts,
interruptions and the slot's final result on
standard error. Recording alone grants no combat control.
A failed game connection or unconfirmed camp fails that slot without stopping
its peers. Game workers do not reconnect. The process reports failure if any
slot failed.

### Pausing pulls

Anyone in the group other than an agent can say `hold`, `hold up`, `hold on`,
`hold pulls`, `wait`, `not ready`, `one sec`, `1 sec` or `sec` on a line of
its own. Before contact the puller turns back. If a shot is already on
its way, the puller waits for confirmation or the original two-second
deadline without firing again. Once a creature is after the puller or
the tag is confirmed, the puller finishes bringing it home.
The puller waits for each caller to say `ready`, `rdy`, `go`, `back` or
`ok pull`, leave the group or die. It asks `ready?` after 90 seconds and every
three minutes thereafter. Once the puller has asked about your hold,
you can also answer `yes`, `yep` or `y` to release it. If you repeat a
hold or answer `not ready`, those short answers need a fresh question.
You can pause or resume pulls from another zone.
Your hold survives the puller's death or zone change. Movement and silence
never cancel the request. Mana and absence checks still apply.

### Class actions

Camp rules press one of the eight memorized gems for the current recipient.
Beneficial single-target spells require self or a living group member. Harmful
ones require a visible enemy currently fighting the group. A reused spawn ID
invalidates the choice. The manual `--cast-gem` probe remains separate.
A queued spell is pending until a matching landing, failure or timeout.
A resist counts only when it names the spell being cast. A resist is
distinct from a spell that did not take hold. An agent starts a harmful
cast only if the session can stop it. If the target is charmed, the agent
requests a stop and waits for the server's result.

The Rust skill command also accepts a trained, available Feign Death.
Its receipt confirms the skill was used. It cannot establish whether an
enemy stopped pursuing the monk. The version-one ability list stays fixed.

A monk returning outside the camp stops and tries Feign Death once when
two or more enemies have been attacking that monk. It stays still for up
to 30 seconds. It stands sooner if all but one move beyond 40 units, the
monk takes a hit after the first second, its own feign fails or the group
retreats. The first second allows for a blow already on its way. A named
failure still counts immediately. After the press, either the monk's lying
posture or a held-feign report confirms it is down. A different posture,
release of the hold or death ends the wait.
While the monk holds the feign, the pull stays active even below 30%
health. Other members use the monk's visible lying posture. Each client
pauses its five-second stall and 60-second return timers until the monk
stands. Only the monk ignores hits in the first second after pressing.
Other members release the pull as soon as they see a blow land on the prone
monk. Both the monk and the group ignore damage with a spell ID, including
ticks of an earlier spell. The hold ends after 33 seconds even without a stand update.
The extra three seconds allow for that update.
The group still defends itself and takes over enemies that reach camp.
Once the puller is home, members forget enemies that stayed outside camp
and have not swung at the puller for ten seconds. This keeps an old pull's
timer from cutting the next pull short.

A timer and lying down do not prove success. The recording distinguishes
the monk's own failure message, movement out of range, standing and renewed
attacks for fifteen seconds. At stand-up it lists attackers still seen nearby
separately from those whose departure or presence is unknown. An unconfirmed
roll remains unknown.

At a quiet camp, built-in casters sit whenever their mana is below full
and they have nothing else to do. They keep watching for work and get
up to cast, move or respond to a fight. This extra time sitting keeps
the camp goal active, including the puller's search for targets.
The usual low mana and ready thresholds still apply. A caster that has
said ready can stay seated until full.

The current puller's group `inc` or `inc <name>` gets resting members
on their feet before contact, including when an agent takes over pulling.
The call chooses no target. Once combat reaches camp, the fight itself
keeps them up. When the creature dies, gets lost or never follows, the
agent that announced it says `pull cancelled`. An agent that stops for
another reason, such as low health, may still be followed and says nothing.
Only the same puller's cancellation ends the watch.
Without an arrival or cancellation the call expires after 95 seconds.
That covers the 60-second return and up to 33 seconds a monk can spend
using Feign Death and getting back up.

Casters use the inventory gauge's calculated maximum mana when its
inputs are known. A positive value unchanged through 30 seconds of
sitting without casting can establish full mana if that maximum is
unknown or too high. With a known maximum the value must reach at
least a quarter of it. Time standing still never counts toward this
window.

If the server refuses a spell for lack of mana, the cleric waits until
its mana rises above the value at refusal before trying that spell on
anyone. It can sit in the meantime or use a different affordable spell.
Mana that is full, or that only rises while seated, may never pass that
value, so the spell is tried again after 30 seconds in any case.
The member a refused buff was for is left out for a minute, so that the
cleric doesn't get up for it after every bit of mana.

In the run log, `pull_wait` shows what holds the next pull or which
part of the walk is in progress. After a caster calls low mana,
`mana_rest` shows whether it is sitting or what keeps it up. Each
slot logs a line when the reason or member changes and `clear` when
the wait ends, at most one line per second of each kind. A reason that
lasts less than that can go unlogged. `spawn` is a local spawn number and `roster` is a
one-based group position. Zero means the field does not apply or the
identity is unavailable. These lines continue after recording stops.

When the puller is ready to look, `looking_stale` means there was no
observation in the last 250 ms. A fresh look reports `not_holding` for
a different goal or `live_target` if the camp goal still has a living
opponent. `none_seen` means no candidate from that look is still visible.
If none qualify, the nearest rejected candidate supplies the spawn and
reason. `all_skipped` means a previous failure, a deferred approach or
another fight. `outside_plan` means inside camp or outside the planned
areas or names. A valid candidate always takes priority.

At a quiet camp, a cleric with a memorized direct heal uses the first
single-target maximum-health buff it can cast. It checks itself and then
nearby group members. Heals and cures come first. Each buff must leave
enough mana for two casts of the cheapest learned direct heal in the gems.
The cleric estimates duration from observed landings. Once its own buff
is listed, the cleric follows that list and renews the buff if it fades early.
Death, a replaced spawn or a new admission can make a member need the
buff again.
Before the first pull and after a death, the puller waits for the essential
cleric agent to answer a mana check. It cannot see the cleric's private
spell list. A cleric with outstanding buffs withholds its ready reply.

At camp, after heals and cures, a cleric can use a single-target Root
without direct damage. It keeps two heals in reserve. A fleeing enemy
still being chased takes priority. Otherwise the cleric needs at least
two attackers. It skips the tank's opponent and any opponent a majority
of the other swinging members are hitting, using each member's last swing
in the past five seconds. It chooses the lowest remaining spawn ID, or the
second ID when no focus is known.

Only a landing on an NPC counts. The built-in policy leaves a rooted
opponent alone only while another opponent fights the group, and only
until the rooted opponent swings again, even if it misses. One at 25% health
or less is finished like a runner. Root never restricts a model reply.
The cleric waits to cast another Root until death, replacement, a new
admission, movement of at least three horizontal units or the estimated
end of the spell. An unseen early break can delay the next cast.

### Recording class actions

The **class actions log, version 1** accompanies a headless recording.
With `--record-trajectories PATH`, each admitted slot also writes
`PATH.slot-N.class-actions-v1.jsonl`. This log is temporary. Once trajectory
v2 exists, a converter will fold these records into it and the client will
stop writing separate logs. The v1 trajectory format stays unchanged.

The first event identifies the trajectory by file name, with the client
commit, observation revision and log version. Every line carries the slot,
admission ID, most recent observation's `tick_id` and `tick_ms`, elapsed
milliseconds on that client (`at_ms`) and sequence number. Null means
unknown, including the tick before the first observation of an admission.
An admission change resets the tick reference.

A cast or ability press identifies the caster and target by spawn ID and
incarnation (the admission for self, spawn revision for others). A member
number stays with the same person across slots and group changes for the run.
The zero-based `place` indexes the accompanying member or actor bindings.
No character names or chat are copied. A run-wide `cast_id` joins each cast
to its result and later effects. A skill receipt confirms only the press.

Changes to the eight gems give spell, purpose, mana cost, cast time, range
and local readiness. Sources are `own` (own command or message), `seen`
(observed state), `guessed` (inference) or `unknown`. A duration estimate
never proves an ending. The disappearance of a previously listed self buff
records `worn_off`. Loss of sight or shutdown leaves the end unknown.

A worker writes each line as it arrives. A log left by an earlier run is
never overwritten: the next run stops before anyone signs in. A full queue, a write failure or exceeding 16,384 rows per slot fails
the recording. Only a finished log ends with `closed: true`. After a crash
use complete lines only. The last line and queued events may be missing.

### Mana before a pull

A camp plan can set `"essential_roles": ["healer"]` (the default), and
`"essential_players": ["Name"]` for people listed in `players`. A spawn entry can set `"hard": true`.
The puller checks only before leaving. It pauses for "low mana", "low mana, hold pulls"
(also "lom" and "oom") from an essential agent until "ready" or 90 seconds
of silence. Casters repeat every 30 seconds while low between pulls.

A low mana call from an essential player who casts lasts until `ready`.
Only the puller asks `ready?` after 90 seconds and every three minutes
thereafter. A break ending does not clear low mana.

Before a hard pull the puller says "mana check", unless an essential member
is known to be low, and every essential caster agent must answer. It waits up
to 12 seconds, because a caster that has just said something else may only
speak again after ten. A person other than the named healer has five
seconds and can stay silent unless
low. If an agent stays silent, the puller asks again after 30 seconds. A
Warrior never owes a mana reply. The mana check ignores "low mana" and
"ready" from members whose class has no mana. The whole lines "oom?", "lom?", "mana?",
"are you oom", "are you oom?", "you oom" and "you oom?" also ask for a check.

A missing essential member blocks the pull. Ordinary lines wait ten seconds
after the character last spoke. The puller can call "inc <name>" immediately
after a mana check, once per pull. Only whole group lines from current
in-zone players count for mana checks.

Revision 5 reports include
`group_lines_spoken` for rule-driven group lines submitted during the run.
They also include `target_tie_rule_version` for the recorder's
[heuristic tie rule](../../docs/agent-runtime.md#target-ties) and
`assists_requested` for the number of assist requests in complete recorded
frames, whether or not they received an answer.

With target tie rule version 3, the main tank can return to the helpers'
opponent after a taunt. Protecting another member still comes first.
After two seconds without a hit on another member, the tank can switch
if it is fighting alone and a helper's opponent of the same rank has
over five percentage points less health. Version 2 counted shield damage
as a hit. Version 3 excludes marked shield returns from the wait. A melee
hit or damaging spell still restarts it. The tank remembers each helper's
last melee swing for five seconds. Helpers keep their existing targets.

### Spell recovery after death

During a managed run each caster remembers its eight gem positions across
death. At bind it uses the new spellbook to memorize missing spells in
order, waiting for each gem update. It logs requests, confirmations and
readiness. It never overwrites an occupied gem. A conflict or a silent
request after 45 seconds ends that slot's run. A level refusal skips that gem immediately.
Other refusals or interruptions retry after five seconds, up to three
attempts per gem. Skipped gems are logged. Healing and `ready` resume
once the remaining gems return. If the healer has no direct heal available
at its new level, it withholds `ready` and the group ends the run through
normal shutdown. Low mana and recast delays do not trigger this.
An observer who saw the agent healer die
waits for its group `ready` even across the observer's own death.
If the healer returns to sight during a fight, the puller waits until
the fight ends to ask for mana. A `ready` during the fight still counts.

### Rule-based camp healer

Assign one `healer` slot running `--policy heuristic`. For example, use
`"roles": ["main-tank", "puller", "healer", "melee-dps"]`. Optionally set
`"heal_below": [70, 50, 60, 50]` in that same slot order. These are the
defaults for those roles. A group member with no plan slot is healed below
50% health, or below 70% as the plan's `tank_player`. The threshold is exclusive. The healer checks
the group window and its own health. Among those below their limits it heals
the one with the smallest share of their own limit left. It stays out of
melee and the trajectory file.

Memorize a direct, single-target heal and Cure Blindness. Gem order sets
preference among affordable, available spells within range. A refreshed gem
can be used again after recovery and its recast delay. The healer stands
and stops to cast. It infers blindness from observed detrimental
spell landings and the spell file's duration. When another member is
blinded, the healer uses the nearby spell landing report and estimates
duration from the caster's visible level (level one if unknown). A casting
animation alone does not establish blindness. A successful cure clears the
estimate. Effects already active on entry or removed early may be missed.
Injuries below the limit take priority over a cure. The healer returns or
retreats with the camp before resuming casts. A retreat breaks off a cast.

### Run report

Pass `--run-report FILE` to write a new JSON file at shutdown, with or
without a trajectory. The host publishes the finished file from a temporary
file in the same directory and refuses to overwrite an existing report. Scores cover the run clock, including every managed
slot and excluding setup and logout. Decisions count completed intervals,
including heuristic and fallback decisions. Only model intervals with a
timely reply count toward the model share. Death observations are excluded.

Each slot logs its received experience changes. One level is 330 bar
units. The first reading is a baseline. A reset lowers that baseline,
never the running sum. With no comparable pair the sum is null. These
measurements never enter observations. Each confirmed death records the
time to that character's next damaging melee blow against an NPC, or null
if none followed. A wipe means all launched slots (at least two) have died
and none has landed another damaging blow, even after re-entry. Each
subsequent wipe requires a fresh death from every slot. Each NPC kill counts only for its observed killer.
