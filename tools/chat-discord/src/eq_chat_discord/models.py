"""Scene data model and option loading for the chat Discord bot."""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal

MAX_SCENARIO_LENGTH = 300
MAX_EVENT_LENGTH = 300
MAX_MODEL_LINE_LENGTH = 500
MAX_ANSWER_LENGTH = 1900
MAX_LINES = 15
MAX_ANSWER_LINES = 3
MAX_ACTIONS = 3
MAX_ACTION_VALUE_LENGTH = 60
AGENT_LINE_CHANNELS = frozenset({"group", "guild", "say", "shout", "ooc", "auction", "tell"})
ACTION_VALUES: dict[str, frozenset[str]] = {
    "role": frozenset({"puller", "tank", "assist", "healer"}),
    "pulls": frozenset({"hold", "go"}),
    "move": frozenset({"camp", "zone line", "follow", "stay"}),
    "rest": frozenset({"sit", "stand"}),
    "group": frozenset({"invite", "leave"}),
}
FREE_ACTION_NAMES = frozenset({"who", "cast"})
LineKind = Literal["player", "agent", "event", "action"]


class SceneDataError(ValueError):
    """Raised when the scene option data file is missing or malformed."""


@dataclass(frozen=True)
class AgentLine:
    channel: str
    text: str


@dataclass(frozen=True)
class AgentAction:
    do: str
    value: str

    def to_dict(self) -> dict[str, str]:
        return {"do": self.do, "value": self.value}


def one_line(text: str) -> str:
    """Join a multi-line text, so that nobody can write another speaker's line."""
    return " ".join(text.split())


def clean_agent_line(channel: object, text: object) -> AgentLine | None:
    if not isinstance(channel, str) or not isinstance(text, str):
        return None
    cleaned_channel = channel.strip()
    if cleaned_channel not in AGENT_LINE_CHANNELS:
        return None
    cleaned_text = one_line(text)
    if not cleaned_text:
        return None
    return AgentLine(channel=cleaned_channel, text=cleaned_text)


def clean_agent_action(do: object, value: object) -> AgentAction | None:
    if not isinstance(do, str) or not isinstance(value, str):
        return None
    kind = do.strip()
    if kind not in ACTION_VALUES and kind not in FREE_ACTION_NAMES:
        return None
    cleaned_value = one_line(value)
    if not cleaned_value:
        return None
    cleaned_value = cleaned_value[:MAX_ACTION_VALUE_LENGTH].rstrip()
    if not cleaned_value:
        return None
    if kind in ACTION_VALUES and cleaned_value not in ACTION_VALUES[kind]:
        return None
    return AgentAction(do=kind, value=cleaned_value)


@dataclass(frozen=True)
class CharacterProfile:
    name: str
    character_class: str
    level: int
    race: str
    manner: str
    role: str

    def to_dict(self) -> dict[str, object]:
        return {
            "name": self.name,
            "class": self.character_class,
            "level": self.level,
            "race": self.race,
            "manner": self.manner,
            "role": self.role,
        }


@dataclass(frozen=True)
class SceneOptions:
    zones: tuple[str, ...]
    characters: tuple[CharacterProfile, ...]
    scenarios: tuple[str, ...]
    channels: tuple[str, ...]

    def character(self, name: str) -> CharacterProfile | None:
        for profile in self.characters:
            if profile.name == name:
                return profile
        return None


@dataclass(frozen=True)
class SceneLine:
    who: str
    kind: LineKind
    channel: str
    text: str
    ts: float

    def to_dict(self) -> dict[str, object]:
        return {
            "who": self.who,
            "kind": self.kind,
            "channel": self.channel,
            "text": self.text,
            "ts": self.ts,
        }


@dataclass
class Scene:
    zone: str
    character: CharacterProfile
    scenario: str
    channel: str
    role: str
    lines: list[SceneLine] = field(default_factory=list)

    def append(self, line: SceneLine) -> None:
        self.lines.append(line)
        if len(self.lines) > MAX_LINES:
            del self.lines[:-MAX_LINES]

    def recent_lines(self) -> list[SceneLine]:
        return self.lines[-MAX_LINES:]

    def scene_payload(self) -> dict[str, object]:
        return {
            "zone": self.zone,
            "character": self.character.to_dict(),
            "scenario": self.scenario,
            "channel": self.channel,
            "role": self.role,
        }


def _string_list(value: object, field_name: str) -> tuple[str, ...]:
    if not isinstance(value, list) or not value:
        raise SceneDataError(f"{field_name} must be a non-empty list")
    items: list[str] = []
    for item in value:
        if not isinstance(item, str) or not item.strip():
            raise SceneDataError(f"{field_name} entries must be non-empty strings")
        items.append(item.strip())
    if len(set(items)) != len(items):
        raise SceneDataError(f"{field_name} entries must be unique")
    return tuple(items)


def _character_profiles(value: object) -> tuple[CharacterProfile, ...]:
    if not isinstance(value, list) or not value:
        raise SceneDataError("characters must be a non-empty list")
    profiles: list[CharacterProfile] = []
    for item in value:
        if not isinstance(item, dict):
            raise SceneDataError("each character must be an object")
        fields: dict[str, str] = {}
        for key in ("name", "class", "race", "manner", "role"):
            raw = item.get(key)
            if not isinstance(raw, str) or not raw.strip():
                raise SceneDataError(f"character {key} must be a non-empty string")
            fields[key] = raw.strip()
        if fields["role"] not in ACTION_VALUES["role"]:
            choices = ", ".join(sorted(ACTION_VALUES["role"]))
            raise SceneDataError(f"character role must be one of: {choices}")
        level = item.get("level")
        if not isinstance(level, int) or isinstance(level, bool) or level <= 0:
            raise SceneDataError("character level must be a positive integer")
        profiles.append(
            CharacterProfile(
                name=fields["name"],
                character_class=fields["class"],
                level=level,
                race=fields["race"],
                manner=fields["manner"],
                role=fields["role"],
            )
        )
    return tuple(profiles)


def load_scene_options(path: Path) -> SceneOptions:
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise SceneDataError(f"cannot read scene data: {path}") from exc
    except json.JSONDecodeError as exc:
        raise SceneDataError(f"invalid scene data JSON: {path}") from exc
    if not isinstance(raw, dict):
        raise SceneDataError("scene data must be a JSON object")
    characters = _character_profiles(raw.get("characters"))
    if len({profile.name for profile in characters}) != len(characters):
        raise SceneDataError("character names must be unique")
    return SceneOptions(
        zones=_string_list(raw.get("zones"), "zones"),
        characters=characters,
        scenarios=_string_list(raw.get("scenarios"), "scenarios"),
        channels=_string_list(raw.get("channels"), "channels"),
    )


def default_data_path() -> Path:
    return Path(__file__).resolve().parents[2] / "data" / "scene_options.json"
