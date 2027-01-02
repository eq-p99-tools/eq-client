"""Discord-independent scene state, rate limits and model host calls."""

from __future__ import annotations

import asyncio
import time
from collections import deque
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from typing import Literal

from eq_chat_discord.host import HostUnavailable, ModelAnswer, ModelHost
from eq_chat_discord.models import (
    MAX_ANSWER_LENGTH,
    MAX_EVENT_LENGTH,
    MAX_MODEL_LINE_LENGTH,
    MAX_SCENARIO_LENGTH,
    CharacterProfile,
    Scene,
    SceneLine,
    SceneOptions,
)

ASLEEP_TEXT = "The agent is asleep right now"
RATE_LIMIT_TEXT = "You are talking too fast. Wait a moment and try again."
SILENCE_REACTION = "👀"
RATE_LIMIT_REACTION = "⏳"
RATE_WINDOW_SECONDS = 60.0


class SceneError(ValueError):
    """Raised when a scene command cannot be applied."""


class RateLimitError(SceneError):
    """Raised when a person has used up their per-minute limit."""


@dataclass(frozen=True)
class MessageOutcome:
    kind: Literal["ignored", "reply", "silence", "asleep", "rate_limited"]
    text: str | None = None


class PerUserRateLimiter:
    def __init__(self, limit: int, window_seconds: float = RATE_WINDOW_SECONDS) -> None:
        if limit <= 0:
            raise ValueError("limit must be positive")
        self._limit = limit
        self._window = window_seconds
        self._hits: dict[int, deque[float]] = {}

    def allow(self, user_id: int, now: float) -> bool:
        hits = self._hits.setdefault(user_id, deque())
        cutoff = now - self._window
        while hits and hits[0] <= cutoff:
            hits.popleft()
        if len(hits) >= self._limit:
            return False
        hits.append(now)
        return True


def one_line(text: str) -> str:
    """Join a multi-line message, so that nobody can write another speaker's line."""
    return " ".join(text.split())


class ChatService:
    def __init__(
        self,
        *,
        options: SceneOptions,
        host: ModelHost,
        guild_id: int,
        allowed_channel_ids: Iterable[int],
        per_user_per_minute: int = 5,
        clock: Callable[[], float] = time.monotonic,
        wall_clock: Callable[[], float] = time.time,
    ) -> None:
        self.options = options
        self.host = host
        self.guild_id = guild_id
        self.allowed_channel_ids = frozenset(allowed_channel_ids)
        self._limiter = PerUserRateLimiter(per_user_per_minute)
        self._clock = clock
        self._wall_clock = wall_clock
        self._scenes: dict[int, Scene] = {}
        self._answer_lock = asyncio.Lock()

    def location_allowed(self, guild_id: int | None, parent_channel_id: int | None) -> bool:
        return guild_id == self.guild_id and parent_channel_id in self.allowed_channel_ids

    def _default_scene(self) -> Scene:
        return Scene(
            zone=self.options.zones[0],
            character=self.options.characters[0],
            scenario=self.options.scenarios[0],
            channel=self.options.channels[0],
        )

    def _require_scene(self, thread_id: int) -> Scene:
        scene = self._scenes.get(thread_id)
        if scene is None:
            raise SceneError("No active scene in this thread. Start one with /scene start.")
        return scene

    def take_rate_limit(self, author_id: int) -> bool:
        return self._limiter.allow(author_id, self._clock())

    def start_scene(self, thread_id: int, *, author_id: int | None = None) -> Scene:
        if author_id is not None and not self.take_rate_limit(author_id):
            raise RateLimitError(RATE_LIMIT_TEXT)
        scene = self._default_scene()
        self._scenes[thread_id] = scene
        return scene

    def has_scene(self, thread_id: int) -> bool:
        return thread_id in self._scenes

    def set_zone(self, thread_id: int, zone: str) -> None:
        scene = self._require_scene(thread_id)
        if zone not in self.options.zones:
            choices = ", ".join(self.options.zones)
            raise SceneError(f"Choose a zone from the list: {choices}.")
        scene.zone = zone

    def set_character(self, thread_id: int, name: str) -> CharacterProfile:
        scene = self._require_scene(thread_id)
        profile = self.options.character(name)
        if profile is None:
            choices = ", ".join(profile.name for profile in self.options.characters)
            raise SceneError(f"Choose a character from the list: {choices}.")
        scene.character = profile
        return profile

    def set_scenario(
        self,
        thread_id: int,
        *,
        preset: str | None = None,
        text: str | None = None,
    ) -> str:
        scene = self._require_scene(thread_id)
        if preset is not None and text is not None:
            raise SceneError("Choose a listed scenario or type your own text, not both.")
        if preset is not None:
            if preset not in self.options.scenarios:
                raise SceneError("Choose a scenario from the list.")
            scene.scenario = preset
            return preset
        if text is None:
            raise SceneError("Choose a listed scenario or type your own text.")
        cleaned = one_line(text)
        if not cleaned:
            raise SceneError("The scenario text cannot be empty.")
        if len(cleaned) > MAX_SCENARIO_LENGTH:
            raise SceneError(f"The scenario text can be at most {MAX_SCENARIO_LENGTH} characters.")
        scene.scenario = cleaned
        return cleaned

    def set_channel(self, thread_id: int, channel: str) -> None:
        scene = self._require_scene(thread_id)
        if channel not in self.options.channels:
            choices = ", ".join(self.options.channels)
            raise SceneError(f"Choose a channel from the list: {choices}.")
        scene.channel = channel

    def add_event(self, thread_id: int, text: str) -> str:
        scene = self._require_scene(thread_id)
        cleaned = one_line(text)
        if not cleaned:
            raise SceneError("The event text cannot be empty.")
        if len(cleaned) > MAX_EVENT_LENGTH:
            raise SceneError(f"The event text can be at most {MAX_EVENT_LENGTH} characters.")
        scene.append(
            SceneLine(
                who="Event",
                kind="event",
                channel=scene.channel,
                text=cleaned,
                ts=self._wall_clock(),
            )
        )
        return cleaned

    def show_scene(self, thread_id: int) -> str:
        scene = self._require_scene(thread_id)
        character = scene.character
        return "\n".join(
            [
                "**Scene settings**",
                f"Zone: {scene.zone}",
                (
                    f"Character: {character.name} "
                    f"({character.race} {character.character_class}, level {character.level}) "
                    f"— {character.manner}"
                ),
                f"Scenario: {scene.scenario}",
                f"Channel: {scene.channel}",
            ]
        )

    def reset_scene(self, thread_id: int) -> Scene:
        self._require_scene(thread_id)
        scene = self._default_scene()
        self._scenes[thread_id] = scene
        return scene

    async def handle_message(
        self,
        *,
        guild_id: int | None,
        parent_channel_id: int | None,
        thread_id: int,
        author_id: int,
        author_name: str,
        text: str,
    ) -> MessageOutcome:
        if not self.location_allowed(guild_id, parent_channel_id):
            return MessageOutcome("ignored")
        scene = self._scenes.get(thread_id)
        if scene is None:
            return MessageOutcome("ignored")
        cleaned = one_line(text)
        if not cleaned:
            return MessageOutcome("ignored")
        if not self.take_rate_limit(author_id):
            return MessageOutcome("rate_limited")

        async with self._answer_lock:
            character_name = scene.character.name
            channel = scene.channel
            scene.append(
                SceneLine(
                    who=author_name,
                    kind="player",
                    channel=channel,
                    text=cleaned,
                    ts=self._wall_clock(),
                )
            )
            payload = scene.scene_payload()
            lines: list[dict[str, object]] = []
            for line in scene.recent_lines():
                item = line.to_dict()
                item["text"] = line.text[:MAX_MODEL_LINE_LENGTH]
                lines.append(item)
            try:
                answer: ModelAnswer = await self.host.reply(payload, lines)
            except HostUnavailable:
                if self._scenes.get(thread_id) is not scene:
                    return MessageOutcome("ignored")
                return MessageOutcome("asleep")
            if self._scenes.get(thread_id) is not scene:
                return MessageOutcome("ignored")
            if answer.silence:
                return MessageOutcome("silence")
            if answer.text is None or not answer.text.strip():
                return MessageOutcome("asleep")
            reply_text = answer.text.strip()[:MAX_ANSWER_LENGTH]
            scene.append(
                SceneLine(
                    who=character_name,
                    kind="agent",
                    channel=channel,
                    text=reply_text,
                    ts=self._wall_clock(),
                )
            )
            return MessageOutcome("reply", reply_text)
