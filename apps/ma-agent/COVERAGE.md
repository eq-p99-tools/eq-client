# Private play coverage

Use only on operator-authorized private worlds. [The bridge guide](README.md)
describes arguments and setup. This inventory tracks what the controller can
request, how each host handles it and what an operator can verify offline.
Shared offline cases compare both hosts for invitations, speech, attack,
targeting and camp. They establish no live server behavior.

## Tool inventory

**Shared** means both hosts implement a route. Targeting, movement and camp
in particular can give different results. **Graphical only** means the other
host lacks the required observation or executor. The remaining tables distinguish
**missing** gameplay controls, operations **unavailable** by design and
**presentation only** evidence.

Start with `session_state`. Both hosts list implemented actions in
`supported` and the current, potentially smaller set in `capabilities`.
The target method is `scene_click` or `nearest_name`. Older hosts can leave
these additional fields unknown. Neither list grants authority over an actor. A read inspects status without issuing a
gameplay request. Other routes name the actual local request operation.

| Tool | Route | Status | Graphical prerequisite and execution | Windowless prerequisite and execution | Effect to verify or unresolved gap |
| --- | --- | --- | --- | --- | --- |
| `session_state` | read | shared | Read phase, host, connection, occupied selection slots and camp evidence. | Same lifecycle view for one admission. No selection list. | Read the current world and capabilities again on change. A closed status can retain final evidence. |
| `observe` | read | shared | Read admitted player, target, nearby actors, inventory, group and combat. | Read admitted player, target, nearby actors, inventory, group and limited combat. | Compare observation and connection revisions, zone and admission. Missing fields and null health stay unknown. |
| `nearby_page` | read | shared | Pass a non-null `nearby_next` from `observe` as `revision` to read up to 12 more actors. | Read the same bounded second page from the original observation. | `truncated` means more candidates existed beyond 24. Use the actor’s own revision for targeting. Reading a page never refreshes the observation. |
| `changes_since` | read | shared | Use `event_cursor` from `observe`, then the last returned `cursor` for this admission. | Read the same ordered entries during the current visit. | Observe again after a gap. Losing only combat reports preserves the ordinary action checks and expiry. Check outstanding receipts with `operation`. |
| `operation` | read | shared | Resolve a pending receipt or find the owned run in current or recent runs. | Resolve a pending receipt or inspect the owned run, including local queue results. | Match request and run IDs. An accepted request can still fail. Never retry based on a timeout. |
| `stop` | stop | shared | Request cancellation of this bridge's active run. | Only this bridge's active move, approach or face run can stop. | Wait for terminal status. A submitted effect can still happen. |
| `enter_world` | enter_world | graphical only | Recheck selection ID, list, slot, connection and selection screen before choosing the character. | Unavailable. Operator chooses at startup. | Wait for a new world admission. Selection or a queued entry alone is insufficient. |
| `camp` | act | shared | From the same world request ordinary `/camp` to character selection. | Check both sit and leave commands, then queue them for desktop camp. | Match the departing admission and destination. Only `logout_reply` confirms logout. Local deadline, partial send or lost connection leave uncertainty. |
| `target` | act | shared | Click an observed spawn with an empty cursor through the scene picker. | Requires targeting, observed ID and revision, empty cursor and the same nearest display-name match. | Check the selected incarnation again. Windowless completion requires matching target submission and intent. It proves no mesh hit or line of sight. |
| `say` | act | shared | Send a plain local chat step, 1-120 printable ASCII bytes. | Requires talking capability. Queue one common-language say for this admission. | Observe on a second character. Local completion proves no delivery. |
| `move` | act | shared | Hold forward, back, strafe or turn for 1-5000 ms through input. | Requires a current dry movement permit and matching worker responses. | Compare actual position and heading. Check blockage, partial progress and release. |
| `face` | act | shared | Turn to an absolute heading from 0 through 511. | Same movement permit. A matching heading may need no input. | Reobserve heading. A local turn does not establish a server position. |
| `approach` | act | shared | Bind the selected actor and revision to a bounded approach for 1-5000 ms, range 1-100. | Turn and walk on prepared static ground. Require the same selection and recheck range after outstanding steps settle. | Check distance to the same actor and stop on replacement. |
| `group_invite` | act | shared | Recheck a selected other player and absence of an invitation before the outgoing `/invite`. | Use the same observed player and offer checks to queue a typed invite. | Verify rosters on both clients. A late invitation must not turn this into a join. |
| `group_accept` | act | shared | Bind the observed invitation ID to the incoming meaning of `/invite`. | Require the same offer at observation and dispatch before queuing a follow. | Recheck membership after acceptance. A replacement or expired offer cannot authorize joining. |
| `wait_group` | read | shared | Compare group outcome, roster, leader and invitation against the stored observation in the same world. | Read the same roster and invitation fields. A queued follow proves no membership. | A cleared invitation can mean expiry. Reobserve before acting. |
| `attack_on` | act | shared | Guard `/attack on` with combat capability and the selected actor revision. | Check combat availability, posture, target identity and current latch before queueing. | Inspect `attack_on` and the same selected actor. Local intent cannot prove a hit. |
| `attack_off` | act | shared | Explicit off in the observed world, also after target clear. | Queue a state change if combat is available and no automatic off waits. | Inspect the latch and `off_pending`. A full queue can refuse manual off. |
| `cast` | act | shared | Require casting, matching selection and unchanged gem 1-8 and spell ID for `/cast`. Ordinary rules determine aim. | Require installed spell data, a ready gem and unchanged selection. Refuse automatic standing and unobserved pet redirects. | Compare pending spell, active cast and landing count. A press or landing record cannot establish healing, damage or lack of a resist. |
| `interrupt` | act | shared | Require stop capability and the same active spell and cast revision for `/stopcast`. | Recheck the active cast, local spell definition and stop eligibility. | Check `interruption_revision` and cast state. An absent cast alone gives no cause. |
| `group_decline` | act | shared | Recheck the observed invitation before declining. | Queue a decline bound to the same inviter and invitation. | Check the next roster and invitation. Submission alone proves neither delivery nor a roster change. |
| `group_leave` | act | shared | Require unchanged membership under another leader. | Queue a leave only under the same roster and leader. | Check the next roster and invitation. Submission alone proves neither delivery nor a roster change. |
| `group_disband` | act | shared | Require the same roster, leadership and empty selection. | Request disband only with observed leadership and a clear selection. | Check the next roster and invitation. Submission alone proves neither delivery nor a roster change. |
| `assist` | act | shared | Recheck the selected player and refuse automatic attack on assist. | Bind the request to the observed player and a free cursor. | Check for a new selected actor. A response can clear the target. |
| `tell` | act | shared | Send one typed tell. | Queue a literal named tell. | Only a separate recipient can confirm delivery. |
| `group_chat` | act | shared | Check the observed group before sending. | Require the same group before queueing. | Only a separate recipient can confirm delivery. |
| `guild_chat` | act | shared | Check the observed guild before sending. | Require the same guild before queueing. | Only a separate recipient can confirm delivery. |
| `raid_chat` | act | shared | Check the observed raid before sending. | Require the same raid before queueing. | Only a separate recipient can confirm delivery. |

Use `session_state` before entry or camp and `observe` before other actions.
The bridge refreshes status before dispatch. An actor reference includes its
spawn ID and revision. Do not reuse it across admissions. Missing input
authority blocks a watched run. The graphical client records actual player
input. The windowless observation publishes zero and inactive for a host
without that input path. It cannot demonstrate physical takeover.

For [windowless movement](../ma-headless/README.md#optional-movement-on-dry-terrain),
start with `--eq-dir <installation> --allow-movement` and wait for the relevant
capability. Require supported static dry terrain, calibration and a valid
movement permit. Liquid regions, observed doors and moving platforms can
withdraw support. A move needs matching local worker replies and a position
or heading change. Check server effects separately.

## Local request operations

These are the [file protocol](../../crates/eq-client-script/src/control/protocol.rs)
operations. Reads in the tool table inspect existing status directly. In
particular, `session_state` does not submit a `status` packet.

| Operation | Status | Dispatch and boundary |
| --- | --- | --- |
| `act` | shared | One typed action bound to expected world and observation revision. See the tool table for host limits. |
| `enter_world` | graphical only | Pre-admission slot selection bound to the advertised list. |
| `stop` | shared | Match an owned run ID. Windowless cancellation is limited to movement. |
| `status` | graphical only | Local harness refresh. No MCP write for this operation. |
| `start` | graphical only | Operator-supplied script source. Unavailable to agents by design. |
| `runbook_start` | graphical only | Begin a local checklist outside MCP. |
| `runbook_result` | graphical only | Record the producer's assessment with optional evidence. No independent confirmation. |
| `runbook_export` | graphical only | Export an existing checklist locally. No agent file tool. |

## Script commands

The graphical [script grammar](../../crates/eq-client-script/src/parse.rs)
has a wider vocabulary than direct control. Each row covers registered script
commands. Status describes the **agent gap** beyond the specific tools above.
Running a script, a macro, a slash line or a synthetic click is never an
implicit capability of either agent host.

| Registered commands | Status | Boundary |
| --- | --- | --- |
| `login`, `wait_servers`, `server`, `wait_select`, `select`, `delete`, `create`, `create_refused`, `wait_online`, `quit` | unavailable | No credential, account management, character mutation or process control tool. Only guarded graphical entry and ordinary camp have direct routes. |
| `wait_zone`, `cross_zone`, `travel_to`, `wait_relocation`, `wait_dead` | missing | No persistent transition and recovery contract. |
| `abort_if`, `runbook_mark`, `wait_text`, `forget_text`, `wait`, `trace`, `report` | unavailable | Harness timing, abort, text and report facilities. Read bounded status instead. |
| `slash`, `social`, `gm`, `chat` | unavailable | No raw commands, macro, administrative action or arbitrary channel access. `say` accepts only one plain line. |
| `boat`, `face`, `move`, `with_drops`, `approach`, `keep_away`, `chase`, `walk`, `walk_to`, `walk_exit` | missing | Only the specific bounded directions, absolute heading and target approach above. No general route, pursuit, station approach or boat control. |
| `train_aa`, `activate_aa`, `aa_split`, `accept_task`, `decline_tasks`, `remove_task`, `task_history` | missing | Advancement and task state, eligibility and outcome tracking. |
| `give`, `interact`, `popup`, `answer_sacrifice`, `inspect_player`, `raid_motd`, `raid_note`, `inspect_note`, `inspect_link`, `compose_link`, `compose_owned_link` | missing | Identity-bound interactions, consent and social data. |
| `press`, `hold`, `key_down`, `key_up`, `click`, `right_click`, `click_with`, `right_click_with`, `hover`, `hold_click` | unavailable | General input injection stays outside MCP. A targeted actor click does not enable other click targets. |
| `drag`, `resize`, `wheel`, `look`, `camera`, `sound`, `screenshot` | presentation only | Window geometry, zoom, view, audio and capture require the graphical host. |

These inventories classify the underlying routes. For a family with a
direct tool, the status covers only the named subset. The gameplay gaps
below still apply to the rest. A key or button can start an action without
becoming a tool itself. Slash handlers are listed by module, omitting the
usual `::command_line` suffix. Duplicate registrations share one entry.

## Command families

| ClientCommand | Status | Boundary |
| --- | --- | --- |
| `SelectServer`, `ChooseServerFilters`, `CreateCharacter`, `DeleteCharacter`, `GenerateName` | unavailable | The operator owns login, server choice and character changes. |
| `SelectCharacter` | graphical only | Only an observed slot through `enter_world`. |
| `Chat` | shared | Only plain `say` in the current admission. |
| `ItemList` | unavailable | Item list invitations and presence checks remain with the player. |
| `SendChat`, `Report` | unavailable | No unrestricted message or report submission. |
| `Target`, `Group`, `Combat` | shared | Only observed selection, guarded invite and accept, and the explicit attack latch. |
| `Leave`, `Posture` | shared | Camp only. A sit during departure does not expose standalone posture control. |
| `Motion`, `Step` | shared | Only bounded movement and heading, with separate host requirements. |
| `Casting` | shared | Gem and interrupt only. No general spell or song controls. |
| `Spellbook`, `Inventory`, `Item`, `Container`, `Food`, `Poison`, `Buff`, `Bandolier` | missing | Need item, spell and effect identities and corrected state after changes. |
| `Looting`, `Merchant`, `Trade`, `Coins`, `Purchase`, `Bazaar` | missing | Need a current offer, balances including adventure and leadership points, and correlated results. |
| `Boat`, `Zoning`, `Door` | missing | Need interaction, transfer and travel state. |
| `Social`, `Setting`, `Skill`, `Corpse`, `Pet`, `Answer`, `Consent`, `Duel`, `Inspect` | missing | Need scoped subjects and results. Prompts require explicit authorization. |
| `Listing`, `Name`, `Advancement`, `Raid`, `Who`, `Guild`, `Task` | missing | Need social, progression and task state with permission checks. |
| `Vitals`, `Hazard` | unavailable | The client owns automatic health and hazard reports. Survival observations remain incomplete. |

## Script steps

| Step | Status | Boundary |
| --- | --- | --- |
| `Login`, `WaitServers`, `Server`, `WaitSelect`, `DeleteCharacter`, `Create`, `CreateRefused`, `WaitOnline`, `Quit` | unavailable | The local harness and operator own startup and exit. |
| `Select` | graphical only | Only a listed slot. |
| `WaitZone`, `CrossZone`, `Travel`, `WaitRelocation`, `WaitDead` | missing | Need transition and recovery observations. |
| `AbortIf`, `RunbookMark`, `WaitText`, `ForgetText`, `Wait`, `Trace`, `Report` | unavailable | Harness controls only. |
| `Slash`, `Social`, `Gm`, `Press`, `Hold`, `KeyDown`, `KeyUp`, `RightClick`, `ClickWith`, `HoldClick` | unavailable | No arbitrary commands, macros or input. Typed actions can still produce one guarded slash step. |
| `FaceHeading`, `Move`, `Approach`, `Chat` | shared | Limited to the directions, heading, selected target approach and guarded speech in the tool table. |
| `Face`, `WithDrops`, `KeepAway`, `Chase`, `ApproachObject`, `Walk`, `WalkPlace`, `WalkObject` | missing | No unrestricted pursuit, movement policy or route navigation. |
| `AlternateAdvancement`, `Task`, `Give`, `Interact`, `InspectPlayer`, `RaidText`, `InspectNote`, `InspectLink`, `ComposeLink`, `ComposeOwnedLink` | missing | Need scope, permissions and state after each change. |
| `Click` | graphical only | Only the picker for `target`. The windowless host uses the selection identity directly. |
| `Drag`, `Resize`, `PressWindow`, `WorldWheel`, `PreviewWheel`, `WorldLook`, `Camera`, `Hover`, `Sound`, `Screenshot` | presentation only | Window, view, sound and capture stay in graphical tests. |

## Graphical controls

| ClickTarget | Status | Boundary |
| --- | --- | --- |
| `Spawn` | graphical only | The graphical `target` uses the actual picker. |
| `World`, `Button`, `Slash` | unavailable | No arbitrary coordinate, named button or command injection. |
| `Health`, `Ability`, `Attack`, `GroupJoin`, `SpellGem`, `HotButton` | missing | No general shortcut or button API. Use the scoped attack, accept and gem tools where offered. |
| `Slot`, `Scribe`, `Store`, `Destroy`, `Drop`, `BookRow`, `MemorizeGem`, `Trade`, `Give`, `Coins`, `Pick`, `Combine`, `BookPlace`, `BookEdit` | missing | Require exact inventory, currency, merchant, trade, container or book state. |
| `Training`, `TrackRow`, `SkillRow`, `TaskRow`, `Track`, `Raid`, `RaidRow`, `RaidNotesRow`, `Buff`, `Answer`, `Dialog`, `Sacrifice` | missing | Need skill, task, raid, effect and prompt identities. |
| `MapEndFind`, `MapWalk`, `MapTravel`, `Object`, `Door` | missing | Need a route or actionable object and completion evidence. |
| `CharacterList`, `BugType`, `ReportBox` | unavailable | Selection is limited to guarded entry. No raw list control or report tool. |
| `Tint`, `ChatTab`, `ActionsWindow`, `Toggle`, `TitleBox`, `Done`, `Scroll`, `Tab`, `Option`, `Filter`, `Slider`, `KeyFilter`, `Choice`, `Page`, `Map`, `MapVisibility`, `MapLabel`, `MapSpot`, `MapControl`, `BookPage` | presentation only | Local display, preferences, reading and map controls. Gameplay changes triggered by a UI gesture still require their own controls. |

## Player keys

| Key action | Status | Boundary |
| --- | --- | --- |
| `Attack`, `Forward`, `Back`, `StrafeLeft`, `StrafeRight`, `TurnLeft`, `TurnRight` | shared | Explicit attack state and bounded directions only. No toggle or held key injection. |
| `Gem` | shared | A scoped gem press requires current spell and actor identities. |
| `Toggle`, `Fullscreen`, `CloseTopWindow`, `HotbarPage`, `FreeCamera`, `CameraUp`, `CameraDown`, `LookUp`, `LookDown`, `CenterView`, `ZoomIn`, `ZoomOut`, `CycleView`, `FirstPersonView`, `ChaseView`, `ActionsPage`, `Screenshot` | presentation only | Window, camera and display controls. |
| `TargetSelf`, `TargetParty`, `NearestPlayer`, `NearestNpc`, `CyclePlayers`, `CycleNpcs`, `LastTarget`, `ClearTarget`, `TargetNext`, `TargetPrevious`, `ToggleTarget`, `Consider`, `Hail` | missing | Need target cycling, selection history, assessment and directed hail. |
| `Loot`, `Trade`, `Use`, `Sit`, `SitStand`, `Duck`, `Stand`, `Slot`, `BindSlot`, `ClearSlot`, `CombatSlot` | missing | Need scoped world interaction, posture, hotbuttons and combat abilities. |
| `CameraForward`, `CameraBack`, `CameraLeft`, `CameraRight`, `Jump`, `Walk`, `Autorun` | missing | No camera-relative movement, jump, gait or persistent running. |
| `ToggleQol`, `Line`, `Chat` | unavailable | No settings changes or raw input. See the individual key commands below. |

## Key commands

| Key command | Status | Boundary |
| --- | --- | --- |
| `InviteFollow`, `Camp`, `Say` | shared | Separate invite and accept intents, host-specific departure and nearby speech only. |
| `StopCast` | shared | Only a still-active observed cast can be interrupted. |
| `Who`, `Disband`, `ReplyTarget`, `Tell`, `Reply`, `Emote`, `Channel` | missing | Need query, membership, reply context and channel state. |

## Slash handlers

| Handler | Status | Boundary |
| --- | --- | --- |
| `map::find`, `motion`, `tracking`, `piloting`, `target`, `slash`, `slash::assist_line` | missing | Need find, advanced movement, tracking, boat control, target shortcuts and unselected assists. |
| `combat`, `cast_loot`, `targeted`, `shield`, `abilities`, `disciplines`, `hud::melody`, `pet` | missing | No general combat, class actions, target interaction, song list or pet orders. See bounded attack, cast and interrupt above. |
| `contacts`, `sharing`, `sharing::autosplit_line`, `raid::details`, `guild`, `surname`, `bandolier`, `languages`, `motd`, `player_notes`, `whereabouts`, `chat_channels`, `emotes`, `who`, `raid`, `names` | missing | Need contacts, split policy, raid, guild, name, equipment, location and channel state. |
| `corpses`, `inventory::auto`, `spellbook::sets`, `trade::no_drop`, `bazaar` | missing | Need corpse and item custody, spell sets, trade and market evidence. |
| `chat_channels::item_list_line` | unavailable | The agent cannot join an item list or answer a presence check. |
| `safe_lock`, `safe_lock::hold_line`, `reports`, `login`, `local_settings`, `socials`, `fastdrop`, `output_file`, `logs` | unavailable | No lock, report, login, settings, macro, file or log tool. |
| `commands::help`, `view_words`, `net_stats`, `music_player`, `face_pick`, `options_windows`, `load_skin`, `device_pixels` | presentation only | Local help, display, sound and customization remain graphical. |
| `game_commands` | missing | The fallback handles many distinct actions. See individual commands below. |

## Game slash commands

| Command | Status | Boundary |
| --- | --- | --- |
| `camp`, `invite` | shared | Only ordinary host-specific camp and the two guarded meanings of bare invite. |
| `afk`, `anonymous`, `roleplay`, `random`, `emote`, `who` | missing | Need listing, random result and chat events. |
| `sheathe`, `aggressive`, `rewind`, `spellscribe`, `assist`, `stopsong`, `pet`, `sit`, `stand`, `ranged`, `harmtouch`, `layonhands`, `stoptracking` | missing | Need stance, relocation, spell, combat, posture and skill results. |
| `raidinvite`, `makeraidleader`, `raidaccept`, `raiddecline`, `raiddisband`, `disband`, `consent`, `deny`, `corpse`, `corpsedrag`, `corpsedrop` | missing | Need group and raid membership, permissions and corpse identities. |
| `movelog`, `webupdate` | unavailable | No agent server reports. |

The [slash resolver](../../crates/eq-client-render/src/commands.rs)
also knows the following full player spellings, including aliases and local
additions. The status covers the nearest direct operation. Recognizing a
word does not establish a working handler or a capability in the current
session. Abbreviations resolve through the same table. Administrative
entries are excluded. No tool accepts a raw slash command.

## Player slash words

| Player word | Status | Boundary |
| --- | --- | --- |
| `say`, `'`, `target`, `attack`, `invite`, `camp` | shared | Only the guarded tools for nearby speech, selection, attack state, invitation and camp. |
| `cast`, `stopcast` | shared | An observed gem and cast identity are required. |
| `who`, `consider`, `played`, `ignore`, `anonymous`, `afk`, `duel`, `decline`, `friends`, `pet`, `yell`, `motd`, `random`, `roleplay`, `lfg`, `whotarget`, `language`, `rtarget`, `findpc`, `inspect`, `inspectbuffs`, `toggleinspect`, `location` | missing | Queries, listing, targeting, pet commands, languages and social state. |
| `msg`, `send`, `ttell`, `shout`, `auction`, `ooc`, `reply`, `channel`, `chat`, `join`, `leave`, `leaveall`, `list`, `announce`, `1`, `2`, `3`, `4`, `5`, `6`, `7`, `8`, `9`, `10`, `autojoin` | missing | Aliases, reply identity, subscriptions and channels. |
| `guildinvite`, `guildremove`, `guilddelete`, `guildstatus`, `guildleader`, `guildwar`, `guildpeace`, `guildmotd`, `getguildmotd` | missing | Guild administration, status and permissions. |
| `consent`, `split`, `autosplit`, `corpse`, `corpsedrag`, `corpsedrop`, `deny`, `loot`, `lootnodrop`, `fastdrop`, `open`, `autoinventory`, `bandolier`, `potionbelt`, `claim`, `veteranReward`, `barter`, `buyer`, `bazaar`, `trader` | missing | Consent, item custody, currency and transactions. |
| `stopsong`, `shield`, `discipline`, `follow`, `trackplayers`, `stoptracking`, `sit`, `stand`, `book`, `doability`, `tracksort`, `trackfilter`, `targetgroupbuff`, `tgb`, `dismount`, `memspellset`, `autofire`, `rewind`, `melody`, `spellscribe`, `alternateadv`, `sheathe`, `aggressive`, `boat`, `ranged`, `harmtouch`, `layonhands` | missing | Ability, spell, tracking, travel and posture controls. |
| `assist`, `disband`, `tell`, `gsay`, `rsay`, `guildsay` | shared | Assist a selected player, resolve an observed group decision or send a literal line to a checked audience. |
| `makeleader`, `gmarknpc`, `rmarknpc`, `marknpc`, `clearmarks`, `makeraidleader`, `raidinvite`, `raiddecline`, `raidaccept`, `raiddisband`, `setloottype`, `addraidlooter`, `removeraidlooter` | missing | Leadership, membership, marks and loot roles. |
| `dzlisttimers`, `dzaddplayer`, `dzremoveplayer`, `dzswapplayer`, `dzmakeleader`, `dzplayerlist`, `dzquit`, `taskaddplayer`, `taskremoveplayer`, `taskplayerlist`, `taskmakeleader`, `tasktimers`, `taskquit` | missing | Expeditions, task choices and group timers. |
| `feedback`, `quit`, `petition`, `guidehelp`, `testbuffme`, `beta`, `betabuff`, `exit`, `report`, `log`, `movelog`, `bugreport`, `safelock`, `webupdate`, `viewpetition`, `deletepetition`, `system`, `url`, `www`, `outputfile`, `social`, `pause` | unavailable | Reports, environment, server utilities, external links, files, process exit and macros are outside agent authority. |
| `surname`, `changename`, `setstartcity`, `resetaas`, `resetCreationServer` | unavailable | No character mutation or reset authority. |
| `filter`, `shownames`, `keys`, `mp3`, `map`, `indicator`, `time`, `hidecorpses`, `reverb`, `help`, `note`, `usercolor`, `mcicontrol`, `dynamiclights`, `chatfontsize`, `reversesound`, `invwinlabels`, `mousespeed`, `gems`, `showspelleffects`, `combatmusic`, `mixahead`, `charinfo`, `showgrass`, `dopropertinting`, `fullscreen`, `viewport`, `clearchat`, `loadskin`, `dzhelp`, `taskhelp`, `bodytint`, `shadows`, `adriver`, `sdriver`, `netstats`, `resetwindows`, `popmail`, `particledensity`, `facepick`, `raidwindow`, `fontface`, `uiscale` | presentation only | Display, sound, customization, help and local windows. |
| `hotbutton` | missing | Need slot identity, binding and activation evidence. |
| `vplay`, `vtell`, `vgroup`, `vraid` | missing | Voice command playback and delivery have no direct tools. |
| `emote`, `:`, `me`, `kiss`, `smile`, `hail`, `frown`, `laugh`, `cry`, `chuckle`, `hug`, `poke`, `bow`, `bounce`, `panic`, `nod`, `rofl`, `wave`, `cheer`, `gesture`, `rude`, `flipoff`, `bird`, `finger`, `agree`, `amaze`, `apologize`, `applaud`, `plead`, `bite`, `bleed`, `blink`, `blush`, `boggle`, `bonk`, `bored` | missing | Emotes and directed greetings require the intended recipient and independent confirmation. |
| `brb`, `burp`, `bye`, `cackle`, `calm`, `clap`, `comfort`, `congratulate`, `cough`, `cringe`, `curious`, `dance`, `drool`, `duck`, `eye`, `gasp`, `giggle`, `glare`, `grin`, `groan`, `grovel`, `happy`, `hungry`, `introduce`, `jk`, `kneel`, `lost`, `massage`, `moan`, `mourn`, `peer`, `point` | missing | No emote tool or independent delivery observation. |
| `ponder`, `puzzle`, `raise`, `ready`, `roar`, `salute`, `shiver`, `shrug`, `sigh`, `smirk`, `snarl`, `snicker`, `stare`, `tap`, `tease`, `thank`, `thirsty`, `veto`, `welcome`, `whine`, `whistle`, `yawn`, `smack`, `pat`, `fidget`, `flex`, `nudge`, `purr` | missing | No emote tool or independent delivery observation. |

## Gameplay gaps

The following operations are **missing** from the direct interface on both
hosts except where a specific tool above provides a subset. This classification
does not imply that every server supports a feature. Review the actual
[slash handlers](../../crates/eq-client-render/src/slash_commands.rs),
[game commands](../../crates/eq-client-render/src/game_commands.rs),
[script click targets](../../crates/eq-client-script/src/parse.rs)
[input keys](../../crates/eq-client-render/src/key_commands.rs)
and [outbox gates](../../crates/eq-client-core/src/outbox/gate.rs) together.
A recognized slash spelling can be an alias or an unavailable operation.

| Area and ordinary controls | Missing observations, operations and evidence |
| --- | --- |
| Character and session lifecycle | Operator login, server filters, server and initial character choice stay outside agent authority. Missing server transfer and zoning decisions, reconnect, zone re-entry and confirmed recovery of outstanding work. Windowless ends on loss of the original admission. |
| Perception, tracking, map and target keys | At most two pages of twelve nearby candidates. Ground items and changes are bounded. No scene visibility guarantee or reconstruction of missed events. Need target clear, self, group and pet targets, assist, consider, tracking, find and inspection. Recheck actor replacement and range. |
| Health, buffs, posture and survival | Only player and target health percentages when known. Need resources, buff and debuff durations, buff cancellation, rewind, posture, sitting, standing, duck, jump, breath, hazards, unconsciousness and recovery evidence. Distinguish automatic reports from player inputs. |
| Combat, skill, ability, duel, pet and hotbutton owners | Missing ranged attack, weapon stances, combat abilities, disciplines, knight actions, skills, binding wounds, shield, pet orders, duels, AA and melee result events. Observe reuse, eligibility, attempts and actual damage separately. |
| Spellbook, gems, songs and casting | Missing scribing, memorization, forgetting, book edits, spell sets, song stop, melody and non-gem casting. Need target and resource costs, cooldowns, failure, resists and effect evidence. Windowless casting requires the installed spell definitions. |
| Inventory, cursor, equipment and bandolier | Both hosts expose [carried slots](README.md#carried-inventory) in `observe`. Pending frontend moves, worker predictions and stale data differ. Missing unique item custody, cursor details, equipment, move, split, equip, swap, auto-store, drop, destroy, use, food, drink, poison and tint controls. Never infer ownership from a name. |
| Loot, corpses, death and prompts | Missing loot open, take, distribution, consent, drag, summon, respawn, resurrection, sacrifice and dialog answers. Check exact corpse, item, prompt generation, full bags and inventory correction before declaring success. |
| Movement, follow, doors and zoning | Missing navigation, dynamic collision, swimming, ladders, lifts, doors, boats, portals and zone lines. Check progress and support after blocked routes and transfers. A position change alone cannot prove a route is safe. |
| Group, guild, raid and leadership | Need leadership transfer, kick, automatic consent settings, invites beyond groups, permissions, raid membership and notes. Compare rosters at both ends after late or replaced invitations. |
| Chat, contacts and social settings | Missing additional channels, languages, emotes, friend and ignore lists, who, listing flags, links, notes, names and complete chat history. Distinguish local echo, worker submission and delivery. Reports, credentials and private logs stay outside agent access. |
| Merchant, bazaar, bank and trade | Missing merchant lists, prices, buy, sell, trader actions, money, split, deposits, withdrawals, offers, acceptance and cancellation. Check item and coin changes, changed offers, disconnect and unresolved transactions. |
| World interaction, training, tasks and crafting | Missing ground pickups, NPC dialogue, hand-ins, containers, stations, combine, training and quest choices. Bind exact object or slot identities and verify resulting items, currency, skill or task state. |

Require separate operator authorization for irreversible item, currency or
character changes. A missing result stays unresolved. Never replay a transaction
because a timer elapsed.

## Presentation only

Keep pixel picking, button press and release, drag paths, keyboard focus,
window placement, skins, tooltips, chat tabs, fonts, filters, sound, preview
and screenshots in graphical tests. A mouse gesture can initiate a gameplay
operation such as buying an item. Test the item and currency changes on both
hosts separately from whether a button received the release. Test player
takeover on the visible character while another character is active.

### Shared invitation cases

The [invitation cases](../../crates/eq-client-script/src/control/party/testing.rs)
feed both hosts the same offers, withdrawals, replacements and requests.
Each host checks the exact stamped command or refusal and absence of a
duplicate. The first matching offer must already have been visible when
the controller observed the world. Never retry a timed-out invitation
automatically. Check both rosters independently on a private server.

## Checking changes

Run `cargo +1.99.0 test --locked -p ma-agent -p eq-client-script`.
The [inventory tests](src/mcp/tests/coverage.rs) compare these tables with
MCP discovery, the direct capability registry and the script command registry.
They also parse local operations and check how direct actions become steps.
The [typed inventory](../../crates/eq-client-script/tests/control_inventory.rs)
checks command families, script steps, click targets, key commands, slash
registrations, player spellings and fallback game commands. Both inventory
suites run in the [Docs job](../../.github/workflows/lint.yml) on pull
requests and pushes to main. Review private dispatcher branches, nested subcommands
and the effects of individual buttons manually when changing owners.

Compare [graphical dispatch](../../crates/eq-client-render/src/script/control.rs)
and [windowless dispatch](../ma-headless/src/host.rs) with the same controlled
events. Include stale observations, queue refusal, delayed results, cancellation,
replacement, transfer, a changed connection and restart. Verify that both sides
emit the intended commands before comparing effects. In particular, test the
two meanings of `/invite` with a late incoming offer. A passing offline replay
cannot establish private-server behavior or capacity.
