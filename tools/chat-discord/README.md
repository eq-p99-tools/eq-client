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
      "name": "Lyssa Thistledown",
      "class": "Cleric",
      "level": 26,
      "race": "Halfling",
      "manner": "cheerful, scolds the reckless after every fight"
    },
    "scenario": "the group is waiting for a puller in High Keep",
    "channel": "group"
  },
  "lines": [
    {"who": "Aedan", "channel": "group", "text": "anyone know the spawn?"}
  ]
}
```

- `lines` is oldest first and holds **at most 15** lines: human messages, model
  replies (with `who` set to the character name), and `/event` lines (with
  `who` set to `"Event"`). Every line has exactly `who`, `channel` and `text`.
- `channel` in both the scene and the lines is one of `group`, `guild`, `say`,
  `ooc`, `tell`.
- The answer is either `{"text": "…"}` or `{"silence": true}`.
- Any connection error, timeout, non-200 status or malformed answer counts as the
  model host being off. The bot sends `The agent is asleep right now` in the
  thread. `{"silence": true}` puts a small `👀` reaction on the triggering message.

## Commands

- `/scene start` — opens a public thread in an allowed channel. One thread is one
  scene; people write normally in the thread.
- `/scene show` — shows the scene's zone, character, scenario and channel.
- `/scene reset` — resets the settings to the first entries in the data file and
  clears the in-memory history.
- `/zone` — choose a zone from the data file.
- `/character` — choose a character (name, class, level, race, manner) from the
  data file.
- `/scenario` — choose a listed scenario, or supply free `text` up to 300
  characters. Give either one, not both.
- `/channel` — choose `group`, `guild`, `say`, `ooc` or `tell`.
- `/event` — add an event line such as `two goblins come down the stairs`; it
  appears in the thread and goes into the next model call.

All scene-choice and setting commands are used inside a scene thread. All
responses except `/event` and the thread-started notice are ephemeral.

## Fixed rules

- The bot only works on the configured Discord server and in the configured
  parent channels (including their scene threads). Direct messages and all other
  servers/channels are ignored. Starting a scene requires an allowed parent
  channel; arbitrary user-created threads are ignored unless `/scene start`
  registered them.
- Every message and slash response is sent with `allowed_mentions` empty
  (`AllowedMentions.none()`), so model text like `@everyone` can never ping.
- Per-person limit per minute (default 5, configurable); over-limit messages get a
  `⏳` reaction and do not reach the model. One model call runs at a time
  globally.
- Nothing from the conversations is written to disk, and no message text is
  logged. Scene state and the 15-line history are in memory only and are lost on
  restart.
- The token is read from a file outside the repository and is never printed.
- Names in `data/scene_options.json` are invented.

## Choices data file

`data/scene_options.json` is the single data file for the choices: about 10
zones, 6 characters, 8 scenarios and the 5 channels. The first entry of each list
is the default for a new/reset scene.

## Settings and token

Copy `config.example.json` to a path outside the repository, for example
`C:\Users\fluxa\.config\eq-chat-discord\config.json`, and edit:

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

Run the bot (starting it is a later step; Adam creates the Discord bot and
provides the token):

```powershell
uv run eq-chat-discord --config C:\Users\fluxa\.config\eq-chat-discord\config.json
```

Tests use a made-up model host over loopback and fake scene calls; they need no
Discord connection and no token.
