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
    MAX_ACTIONS,
    MAX_ANSWER_LENGTH,
    MAX_ANSWER_LINES,
    MAX_EVENT_LENGTH,
    MAX_MODEL_LINE_LENGTH,
    MAX_SCENARIO_LENGTH,
    AgentAction,
    AgentLine,
    CharacterProfile,
    Scene,
    SceneLine,
    SceneOptions,
    clean_agent_action,
    clean_agent_line,
    one_line,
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
    lines: tuple[AgentLine, ...] = ()
    actions: tuple[AgentAction, ...] = ()
    scene_channel: str | None = None

    @property
    def text(self) -> str | None:
        if self.kind == "reply" and len(self.lines) == 1 and not self.actions:
            return self.lines[0].text
        return None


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
        character = self.options.characters[0]
        return Scene(
            zone=self.options.zones[0],
            character=character,
            scenario=self.options.scenarios[0],
            channel=self.options.channels[0],
            role=character.role,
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
        scene.role = profile.role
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
                f"Role: {scene.role}",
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
            character = scene.character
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
            reply_lines: list[AgentLine] = []
            for raw_line in answer.lines:
                line = clean_agent_line(raw_line.channel, raw_line.text)
                if line is None:
                    continue
                reply_text = line.text[:MAX_ANSWER_LENGTH]
                if not reply_text:
                    continue
                reply_lines.append(AgentLine(channel=line.channel, text=reply_text))
                if len(reply_lines) >= MAX_ANSWER_LINES:
                    break
            reply_actions: list[AgentAction] = []
            for raw_action in answer.actions:
                action = clean_agent_action(raw_action.do, raw_action.value)
                if action is None:
                    continue
                reply_actions.append(action)
                if len(reply_actions) >= MAX_ACTIONS:
                    break
            if not reply_lines and not reply_actions:
                return MessageOutcome("silence")
            for line in reply_lines:
                scene.append(
                    SceneLine(
                        who=character.name,
                        kind="agent",
                        channel=line.channel,
                        text=line.text,
                        ts=self._wall_clock(),
                    )
                )
            for action in reply_actions:
                # A character chosen while the model was thinking keeps its own role.
                if action.do == "role" and scene.character is character:
                    scene.role = action.value
                scene.append(
                    SceneLine(
                        who=character.name,
                        kind="action",
                        channel=channel,
                        text=f"{action.do} = {action.value}",
                        ts=self._wall_clock(),
                    )
                )
            return MessageOutcome(
                "reply",
                lines=tuple(reply_lines),
                actions=tuple(reply_actions),
                scene_channel=channel,
            )
