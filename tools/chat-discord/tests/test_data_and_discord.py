"""Tests for the choices data file, config/token handling and Discord send rules."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
from types import SimpleNamespace

import discord
import pytest

from eq_chat_discord.config import (
    Config,
    ConfigError,
    ensure_token_outside_repo,
    load_config,
    read_token,
)
from eq_chat_discord.discord_bot import (
    LINE_DELAY_RANGE,
    SCENE_START_MESSAGE,
    build_bot,
    message_text_for_model,
    outcome_message_texts,
    reaction_for_outcome,
    send_kwargs,
    send_outcome,
)
from eq_chat_discord.models import (
    AgentAction,
    AgentLine,
    SceneDataError,
    default_data_path,
    load_scene_options,
)
from eq_chat_discord.service import RATE_LIMIT_REACTION, SILENCE_REACTION, MessageOutcome
from tests.helpers import FakeHost, make_service


def test_scene_data_file_has_invented_complete_choices() -> None:
    options = load_scene_options(default_data_path())
    assert len(options.zones) == 10
    assert len(options.characters) == 6
    assert len(options.scenarios) == 8
    assert tuple(options.channels) == ("group", "guild", "say", "ooc", "tell")
    assert "the group is waiting for a puller in High Keep" in options.scenarios
    assert {profile.name: profile.role for profile in options.characters} == {
        "Dornn": "tank",
        "Lyssa": "healer",
        "Orrin": "tank",
        "Tazrin": "assist",
        "Corva": "puller",
        "Hobb": "healer",
    }
    assert default_data_path().read_bytes().endswith(b"\n")
    for profile in options.characters:
        assert profile.name
        assert profile.character_class
        assert profile.race
        assert profile.manner
        assert profile.role
        assert profile.level > 0


def test_scene_data_refuses_character_without_or_with_unknown_role(tmp_path: Path) -> None:
    raw = json.loads(default_data_path().read_text(encoding="utf-8"))

    missing_role = json.loads(json.dumps(raw))
    del missing_role["characters"][0]["role"]
    missing_path = tmp_path / "missing-role.json"
    missing_path.write_text(json.dumps(missing_role), encoding="utf-8")
    with pytest.raises(SceneDataError):
        load_scene_options(missing_path)

    unknown_role = json.loads(json.dumps(raw))
    unknown_role["characters"][0]["role"] = "boss"
    unknown_path = tmp_path / "unknown-role.json"
    unknown_path.write_text(json.dumps(unknown_role), encoding="utf-8")
    with pytest.raises(SceneDataError):
        load_scene_options(unknown_path)


def test_allowed_mentions_are_empty_for_model_answers() -> None:
    kwargs = send_kwargs("@everyone @here <@12345> run")
    mentions = kwargs["allowed_mentions"]
    assert mentions.everyone is False
    assert mentions.users is False
    assert mentions.roles is False
    assert mentions.replied_user is False


def test_outcome_reactions() -> None:
    assert reaction_for_outcome(MessageOutcome("silence")) == SILENCE_REACTION
    assert reaction_for_outcome(MessageOutcome("rate_limited")) == RATE_LIMIT_REACTION
    assert (
        reaction_for_outcome(
            MessageOutcome("reply", lines=(AgentLine("group", "hi"),), scene_channel="group")
        )
        is None
    )
    assert reaction_for_outcome(MessageOutcome("asleep")) is None
    assert reaction_for_outcome(MessageOutcome("ignored")) is None


def test_reply_messages_prefix_other_channels_and_show_actions_as_small_text() -> None:
    outcome = MessageOutcome(
        "reply",
        lines=(
            AgentLine("group", "sure one sec"),
            AgentLine("shout", "anyone at goblins in hk?"),
        ),
        actions=(AgentAction("role", "puller"),),
        scene_channel="group",
    )

    assert outcome_message_texts(outcome) == (
        "sure one sec",
        "**shout:** anyone at goblins in hk?",
        "-# → would do: role = puller",
    )
    assert outcome_message_texts(MessageOutcome("silence")) == ()


def test_send_outcome_sends_each_line_apart_and_keeps_mentions_empty() -> None:
    class FakeChannel:
        def __init__(self) -> None:
            self.sent: list[str] = []
            self.kwargs: list[dict[str, object]] = []

        async def send(self, **kwargs: object) -> None:
            self.sent.append(str(kwargs["content"]))
            self.kwargs.append(kwargs)

    outcome = MessageOutcome(
        "reply",
        lines=(
            AgentLine("group", "sure one sec"),
            AgentLine("shout", "@everyone anyone at goblins in hk?"),
        ),
        actions=(AgentAction("role", "puller"), AgentAction("pulls", "go")),
        scene_channel="group",
    )
    channel = FakeChannel()
    sleeps: list[float] = []

    async def fake_sleep(seconds: float) -> None:
        sleeps.append(seconds)

    asyncio.run(send_outcome(channel, outcome, sleep=fake_sleep, delay=lambda: 1.25))

    assert LINE_DELAY_RANGE == (0.5, 2.0)
    assert channel.sent == [
        "sure one sec",
        "**shout:** @everyone anyone at goblins in hk?",
        "-# → would do: role = puller",
        "-# → would do: pulls = go",
    ]
    assert sleeps == [1.25, 1.25, 1.25]
    for kwargs in channel.kwargs:
        mentions = kwargs["allowed_mentions"]
        assert isinstance(mentions, discord.AllowedMentions)
        assert mentions.everyone is False
        assert mentions.users is False
        assert mentions.roles is False


def test_send_outcome_action_only_sends_one_message() -> None:
    class FakeChannel:
        def __init__(self) -> None:
            self.sent: list[str] = []

        async def send(self, **kwargs: object) -> None:
            self.sent.append(str(kwargs["content"]))

    channel = FakeChannel()
    sleeps: list[float] = []

    async def fake_sleep(seconds: float) -> None:
        sleeps.append(seconds)

    outcome = MessageOutcome(
        "reply",
        actions=(AgentAction("rest", "sit"),),
        scene_channel="group",
    )
    asyncio.run(send_outcome(channel, outcome, sleep=fake_sleep, delay=lambda: 1.0))

    assert channel.sent == ["-# → would do: rest = sit"]
    assert sleeps == []


def test_slash_commands_are_copied_to_the_configured_guild() -> None:
    config = Config(
        guild_id=42,
        allowed_channel_ids=frozenset({10}),
        model_host_url="http://127.0.0.1:8765",
        token_file=Path("token.txt"),
    )
    bot = build_bot(config, make_service(FakeHost()))
    guild_commands = {
        command.name: command for command in bot.tree.get_commands(guild=discord.Object(id=42))
    }

    assert set(guild_commands) == {
        "scene",
        "zone",
        "character",
        "scenario",
        "channel",
        "event",
    }
    scene = guild_commands["scene"]
    assert {command.name for command in scene.commands} == {"start", "show", "reset"}


def test_message_text_for_model_uses_clean_content() -> None:
    message = SimpleNamespace(clean_content="@Aedan hello", content="<@123> hello")
    assert message_text_for_model(message) == "@Aedan hello"


def test_scene_start_message_names_computer_model_and_no_saving() -> None:
    assert "computer model" in SCENE_START_MESSAGE
    assert "does not save what you write" in SCENE_START_MESSAGE


def test_config_and_token_are_read_from_outside_repo(tmp_path: Path) -> None:
    token_file = tmp_path / "token.txt"
    token_file.write_text("made-up-token\n", encoding="utf-8")
    config_file = tmp_path / "config.json"
    config_file.write_text(
        json.dumps(
            {
                "guild_id": 123,
                "allowed_channel_ids": [456, 789],
                "model_host_url": "http://127.0.0.1:8765",
                "token_file": "token.txt",
                "per_user_per_minute": 4,
                "model_timeout_seconds": 12.5,
            }
        ),
        encoding="utf-8",
    )

    config = load_config(config_file)

    assert config.guild_id == 123
    assert config.allowed_channel_ids == frozenset({456, 789})
    assert config.token_file == token_file
    assert config.per_user_per_minute == 4
    assert config.model_timeout_seconds == 12.5
    assert read_token(config) == "made-up-token"

    ensure_token_outside_repo(token_file, tmp_path / "repo")
    with pytest.raises(ConfigError):
        ensure_token_outside_repo(token_file, tmp_path)

    token_file.write_text("", encoding="utf-8")
    with pytest.raises(ConfigError):
        read_token(config)


def test_config_refuses_non_loopback_model_host(tmp_path: Path) -> None:
    config_file = tmp_path / "config.json"
    config_file.write_text(
        json.dumps(
            {
                "guild_id": 123,
                "allowed_channel_ids": [456],
                "model_host_url": "http://192.0.2.1:8765",
                "token_file": "token.txt",
            }
        ),
        encoding="utf-8",
    )
    with pytest.raises(ConfigError):
        load_config(config_file)
