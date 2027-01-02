# eq-chat-discord

Tiny Discord bot for talking to the EverQuest chat model. The bot owns only Discord
and the scene settings. The model and prompt live in a separate model host on
`127.0.0.1`, so no prompt text, model or game logs are in this public repository.

## Model host contract

The bot sends every human message in a scene thread to the model host over loopback:

```http
POST http://127.0.0.1:<port>/reply
Content-Type: application/json
```

Request body:

```json
{
  "scene": {
    "zone": "High Keep",
    "character": {
      "name": "Lyssa",
      "class": "Cleric",
      "level": 26,
      "race": "Halfling",
      "manner": "friendly, main healer of a small guild, talks a lot while medding",
      "role": "healer"
    },
    "scenario": "the group is waiting for a puller in High Keep",
    "channel": "group",
    "role": "healer"
  },
  "lines": [
    {
      "who": "Aedan",
      "kind": "player",
      "channel": "group",
      "text": "anyone know the spawn?",
      "ts": 1735776000.0
    }
  ]
}
```

- `lines` is oldest first and holds **at most 15** lines. Every line has exactly
  `who`, `kind`, `channel`, `text` and `ts`.
- `kind` says who made the line, independent of the display name: `player` for a
  person's Discord message, `agent` for a model reply line (`who` is the
  character name), `action` for a model action (`who` is the character name and
  `text` is `"<do> = <value>"`, e.g. `"role = puller"`), and `event` for an
  `/event` line (`who` is `"Event"`). A player can be named `Event` or the same
  as the character without changing the kind.
- `channel` in the scene is one of the configured choices: `group`, `guild`,
  `say`, `ooc`, `tell`. A line's `channel` is one of `group`, `guild`, `say`,
  `shout`, `ooc`, `auction`, `tell`.
- `role` is the character's role from the data file (`puller`, `tank`, `assist`
  or `healer`) when the scene starts, after `/character`, and after
  `/scene reset`. A `role` action changes the scene's `role`.
- `ts` is Unix epoch seconds (float) when the line was added, so the model host
  can apply its context cutoff.
- Each line's `text` holds no line breaks. A message of several lines becomes one.
- Each line's `text` sent to the model is cut at **500** characters.
- The answer is either `{"silence": true}` or an object with `lines` and/or
  `actions`:

```json
{
  "lines": [
    {"channel": "group", "text": "sure one sec"},
    {"channel": "shout", "text": "anyone at goblins in hk?"}
  ],
  "actions": [{"do": "role", "value": "puller"}]
}
```

- At most **3** lines and **3** actions. `lines` and/or `actions` may be empty and
  there can be actions without any line. Unknown actions and unknown fixed values
  are dropped; an action `value` is one line cut at **60** characters.
- The only actions are: `role` (`puller`, `tank`, `assist`, `healer`), `pulls`
  (`hold`, `go`), `move` (`camp`, `zone line`, `follow`, `stay`), `rest` (`sit`,
  `stand`), `group` (`invite`, `leave`), `who` (free text: what it looks for),
  and `cast` (free text: spell and target).
- Each line's `text` is cut at **1,900** characters before the bot sends and
  remembers it. Each line is its own Discord message, half a second to two
  seconds apart. A line in another channel is prefixed with `**<channel>:**`;
  an action is sent as small text `-# → would do: role = puller`.
- Any connection error, proxy-independent loopback failure, HTTP exception,
  timeout, non-200 status or malformed answer counts as the model host being off.
  The bot sends `The agent is asleep right now` in the thread.
  `{"silence": true}` (or an answer with no lines and no actions) puts a small
  `👀` reaction on the triggering message.

## Commands

- `/scene start` — opens a public thread in an allowed channel and counts against
  the person's per-minute limit. One thread is one scene; people write normally
  in the thread. The first message says you are talking to a computer model and
  that the bot does not save what you write.
- `/scene show` — shows the scene's zone, character, scenario, channel and role.
- `/scene reset` — resets the settings to the first entries in the data file
  (the character's role) and clears the in-memory history.
- `/zone` — choose a zone from the data file.
- `/character` — choose a character (name, class, level, race, manner, role)
  from the data file; the scene takes that character's role.
- `/scenario` — choose a listed scenario, or supply free `text` up to 300
  characters. Give either one, not both.
- `/channel` — choose `group`, `guild`, `say`, `ooc` or `tell`.
- `/event` — add an event line such as `two goblins come down the stairs`; it
  appears in the thread and goes into the next model call.

All scene-choice and setting commands are used inside a scene thread. Changes to
zone, character, scenario and channel are shown to everybody in the thread.
`/scene show` and `/scene reset` answers are ephemeral; `/event` is visible.

## Fixed rules

- The bot only works on the configured Discord server and in the configured
  parent channels (including their scene threads). Direct messages and all other
  servers/channels are ignored. Starting a scene requires an allowed parent
  channel; arbitrary user-created threads are ignored unless `/scene start`
  registered them.
- Every message and slash response is sent with `allowed_mentions` empty
  (`AllowedMentions.none()`), so model text like `@everyone` can never ping.
- Per-person limit per minute (default 5, configurable); `/scene start` counts
  too. Over-limit messages get a `⏳` reaction and do not reach the model. One
  model call runs at a time globally. If the scene is reset or the character or
  channel changes while the model is thinking, the reply uses the character and
  channel remembered before the call, and is dropped if the thread has a new
  scene by then. A `role` action doesn't change a character chosen meanwhile.
  The lines of one answer stay together: the next answer waits for the last one.
- Nothing from the conversations is written to disk, and no message text is
  logged. Scene state and the 15-line history are in memory only and are lost on
  restart.
- Discord's `clean_content` is sent to the model, so mentions appear as `@Name`
  rather than a user ID.
- The token is read from a file outside the repository and is never printed.
- Names in `data/scene_options.json` are invented.

## Choices data file

`data/scene_options.json` is the single data file for the choices: about 10
zones, 6 characters (each with a `role` of `puller`, `tank`, `assist` or
`healer`), 8 scenarios and the 5 channels. The first entry of each list is the
default for a new/reset scene.

## Settings and token

Copy `config.example.json` to a path outside the repository, for example
`~/.config/eq-chat-discord/config.json`, and edit:

- `guild_id` — the one allowed Discord server.
- `allowed_channel_ids` — the parent channel IDs where `/scene start` may run.
- `model_host_url` — loopback only, e.g. `http://127.0.0.1:8765`.
- `token_file` — path to a file holding only the bot token (outside the repo).
- `per_user_per_minute` — optional, default `5`.
- `model_timeout_seconds` — optional, default `30`.

The bot never asks for the token in chat. The token file is plain text with one
token line. The bot needs the Discord **Message Content** intent to read normal
messages in scene threads. Slash commands are synced to the configured guild on
startup.

## Setup and checks

```powershell
cd tools/chat-discord
uv sync
uv run pytest -v
uv run ruff check .
uv run ruff format --check .
```

Run the bot (starting it is a later step; the Discord bot is created separately
and its token is put in the token file):

```powershell
uv run eq-chat-discord --config ~/.config/eq-chat-discord/config.json
```

Tests use a made-up model host over loopback and fake scene calls; they need no
Discord connection and no token.
