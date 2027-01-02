"""Tests for the choices data file, config/token handling and Discord send rules."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from eq_chat_discord.config import (
    ConfigError,
    ensure_token_outside_repo,
    load_config,
    read_token,
)
from eq_chat_discord.discord_bot import reaction_for_outcome, send_kwargs
from eq_chat_discord.models import default_data_path, load_scene_options
from eq_chat_discord.service import RATE_LIMIT_REACTION, SILENCE_REACTION, MessageOutcome


def test_scene_data_file_has_invented_complete_choices() -> None:
    options = load_scene_options(default_data_path())
    assert len(options.zones) == 10
    assert len(options.characters) == 6
    assert len(options.scenarios) == 8
    assert tuple(options.channels) == ("group", "guild", "say", "ooc", "tell")
    assert "the group is waiting for a puller in High Keep" in options.scenarios
    for profile in options.characters:
        assert profile.name
        assert profile.character_class
        assert profile.race
        assert profile.manner
        assert profile.level > 0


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
    assert reaction_for_outcome(MessageOutcome("reply", "hi")) is None
    assert reaction_for_outcome(MessageOutcome("asleep")) is None
    assert reaction_for_outcome(MessageOutcome("ignored")) is None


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
