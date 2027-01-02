"""Shared test helpers: a made-up model host and a no-network service factory."""

from __future__ import annotations

import copy
from collections.abc import Callable
from pathlib import Path

from eq_chat_discord.host import HostUnavailable, ModelAnswer
from eq_chat_discord.models import default_data_path, load_scene_options
from eq_chat_discord.service import ChatService

OPTIONS = load_scene_options(default_data_path())
FIXED_TS = 1_700_000_000.25


def _fixed_wall_clock() -> float:
    return FIXED_TS


class FakeHost:
    def __init__(self, answers: list[ModelAnswer | Exception] | None = None) -> None:
        self.answers = list(answers or [])
        self.requests: list[tuple[dict[str, object], list[dict[str, object]]]] = []

    async def reply(self, scene: dict[str, object], lines: list[dict[str, object]]) -> ModelAnswer:
        self.requests.append((copy.deepcopy(scene), copy.deepcopy(lines)))
        if self.answers:
            answer = self.answers.pop(0)
            if isinstance(answer, Exception):
                raise answer
            return answer
        return ModelAnswer.silent()

    def lines_for(self, index: int) -> list[dict[str, object]]:
        return self.requests[index][1]

    def scene_for(self, index: int) -> dict[str, object]:
        return self.requests[index][0]


def make_service(
    host: FakeHost,
    *,
    guild_id: int = 1,
    allowed_channel_ids: tuple[int, ...] = (10,),
    per_user_per_minute: int = 100,
    clock: Callable[[], float] | None = None,
    wall_clock: Callable[[], float] | None = None,
) -> ChatService:
    kwargs: dict[str, object] = {
        "options": OPTIONS,
        "host": host,
        "guild_id": guild_id,
        "allowed_channel_ids": allowed_channel_ids,
        "per_user_per_minute": per_user_per_minute,
        "wall_clock": wall_clock or _fixed_wall_clock,
    }
    if clock is not None:
        kwargs["clock"] = clock
    return ChatService(**kwargs)  # type: ignore[arg-type]


def offline_host(scene: dict[str, object], lines: list[dict[str, object]]) -> FakeHost:
    return FakeHost([HostUnavailable("offline")])


def data_path(name: str) -> Path:
    return default_data_path().parent / name
