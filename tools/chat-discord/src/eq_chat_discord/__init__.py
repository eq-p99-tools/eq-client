"""Tiny Discord bot for talking to the EverQuest chat model."""

from eq_chat_discord.config import (
    Config,
    ConfigError,
    ensure_token_outside_repo,
    load_config,
    read_token,
)
from eq_chat_discord.host import HostUnavailable, HttpModelClient, ModelAnswer
from eq_chat_discord.models import (
    CharacterProfile,
    Scene,
    SceneDataError,
    SceneLine,
    SceneOptions,
    load_scene_options,
)
from eq_chat_discord.service import (
    ASLEEP_TEXT,
    RATE_LIMIT_REACTION,
    RATE_LIMIT_TEXT,
    SILENCE_REACTION,
    ChatService,
    MessageOutcome,
    RateLimitError,
    SceneError,
)

__all__ = [
    "ASLEEP_TEXT",
    "RATE_LIMIT_REACTION",
    "RATE_LIMIT_TEXT",
    "SILENCE_REACTION",
    "CharacterProfile",
    "ChatService",
    "Config",
    "ConfigError",
    "HostUnavailable",
    "HttpModelClient",
    "MessageOutcome",
    "ModelAnswer",
    "RateLimitError",
    "Scene",
    "SceneDataError",
    "SceneError",
    "SceneLine",
    "SceneOptions",
    "ensure_token_outside_repo",
    "load_config",
    "load_scene_options",
    "read_token",
]
