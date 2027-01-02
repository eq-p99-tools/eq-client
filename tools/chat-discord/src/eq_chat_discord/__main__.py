"""Run the Discord chat bot."""

from __future__ import annotations

import argparse
import logging
from collections.abc import Sequence
from pathlib import Path

from eq_chat_discord.config import (
    ConfigError,
    ensure_token_outside_repo,
    load_config,
    read_token,
)
from eq_chat_discord.discord_bot import build_bot
from eq_chat_discord.host import HttpModelClient
from eq_chat_discord.models import SceneDataError, default_data_path, load_scene_options
from eq_chat_discord.service import ChatService

logger = logging.getLogger(__name__)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Tiny Discord bot for the EQ chat model")
    parser.add_argument(
        "--config",
        type=Path,
        default=Path.home() / ".config" / "eq-chat-discord" / "config.json",
        help="settings JSON outside the repository",
    )
    parser.add_argument(
        "--data",
        type=Path,
        default=None,
        help="scene choices JSON (defaults to data/scene_options.json)",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    logging.basicConfig(level=logging.INFO)
    logging.getLogger("discord").setLevel(logging.WARNING)
    try:
        config = load_config(args.config)
        options = load_scene_options(args.data or default_data_path())
        ensure_token_outside_repo(config.token_file, default_data_path().parents[3])
        token = read_token(config)
    except (ConfigError, SceneDataError) as exc:
        print(exc)
        return 1

    host = HttpModelClient(config.model_host_url, timeout=config.model_timeout_seconds)
    service = ChatService(
        options=options,
        host=host,
        guild_id=config.guild_id,
        allowed_channel_ids=config.allowed_channel_ids,
        per_user_per_minute=config.per_user_per_minute,
    )
    bot = build_bot(config, service)
    logger.info(
        "starting bot guild=%s channels=%s",
        config.guild_id,
        sorted(config.allowed_channel_ids),
    )
    bot.run(token, log_handler=None)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
