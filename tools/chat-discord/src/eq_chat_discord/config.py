"""Settings file loading for the chat Discord bot."""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import urlparse


class ConfigError(ValueError):
    """Raised when the bot settings or token file are missing or malformed."""


@dataclass(frozen=True)
class Config:
    guild_id: int
    allowed_channel_ids: frozenset[int]
    model_host_url: str
    token_file: Path
    per_user_per_minute: int = 5
    model_timeout_seconds: float = 30.0


def _positive_int(value: object, name: str) -> int:
    if isinstance(value, bool):
        raise ConfigError(f"{name} must be a positive integer")
    if isinstance(value, int) and value > 0:
        return value
    if isinstance(value, str) and value.isdigit() and int(value) > 0:
        return int(value)
    raise ConfigError(f"{name} must be a positive integer")


def _loopback_url(value: object) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ConfigError("model_host_url must be a non-empty string")
    url = value.strip()
    parsed = urlparse(url)
    if parsed.scheme != "http" or parsed.hostname != "127.0.0.1":
        raise ConfigError("model_host_url must be http://127.0.0.1:<port>")
    return url


def load_config(path: Path) -> Config:
    config_path = Path(path)
    try:
        raw = json.loads(config_path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise ConfigError(f"cannot read settings file: {config_path}") from exc
    except json.JSONDecodeError as exc:
        raise ConfigError(f"invalid settings JSON: {config_path}") from exc
    if not isinstance(raw, dict):
        raise ConfigError("settings must be a JSON object")

    guild_id = _positive_int(raw.get("guild_id"), "guild_id")
    channels_raw = raw.get("allowed_channel_ids")
    if not isinstance(channels_raw, list) or not channels_raw:
        raise ConfigError("allowed_channel_ids must be a non-empty list")
    allowed_channel_ids = frozenset(
        _positive_int(channel, "allowed_channel_ids entry") for channel in channels_raw
    )

    token_raw = raw.get("token_file")
    if not isinstance(token_raw, str) or not token_raw.strip():
        raise ConfigError("token_file must be a non-empty path")
    token_file = Path(token_raw.strip()).expanduser()
    if not token_file.is_absolute():
        token_file = (config_path.parent / token_file).resolve()

    per_user_raw = raw.get("per_user_per_minute", 5)
    per_user_per_minute = _positive_int(per_user_raw, "per_user_per_minute")

    timeout_raw = raw.get("model_timeout_seconds", 30.0)
    if isinstance(timeout_raw, bool) or not isinstance(timeout_raw, int | float):
        raise ConfigError("model_timeout_seconds must be a positive number")
    if timeout_raw <= 0:
        raise ConfigError("model_timeout_seconds must be a positive number")

    return Config(
        guild_id=guild_id,
        allowed_channel_ids=allowed_channel_ids,
        model_host_url=_loopback_url(raw.get("model_host_url")),
        token_file=token_file,
        per_user_per_minute=per_user_per_minute,
        model_timeout_seconds=float(timeout_raw),
    )


def ensure_token_outside_repo(token_file: Path, repo_root: Path) -> None:
    if token_file.resolve().is_relative_to(repo_root.resolve()):
        raise ConfigError("token_file must be outside the repository")


def read_token(config: Config) -> str:
    try:
        token = config.token_file.read_text(encoding="utf-8").strip()
    except OSError as exc:
        raise ConfigError("cannot read the bot token file") from exc
    if not token:
        raise ConfigError("the bot token file is empty")
    if any(character.isspace() for character in token):
        raise ConfigError("the bot token file must hold one token")
    return token
