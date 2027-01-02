"""Tests for scene settings, limits, silence, host-off and thread isolation."""

from __future__ import annotations

import asyncio

import pytest

from eq_chat_discord.host import HostUnavailable, ModelAnswer
from eq_chat_discord.service import ASLEEP_TEXT, ChatService, SceneError
from tests.helpers import OPTIONS, FakeHost, make_service


def test_wrong_server_channel_and_dm_are_refused_without_calling_host() -> None:
    host = FakeHost()
    service = make_service(host, guild_id=1, allowed_channel_ids=(10,))
    service.start_scene(100)

    outcomes = [
        asyncio.run(
            service.handle_message(
                guild_id=guild_id,
                parent_channel_id=parent_id,
                thread_id=100,
                author_id=1,
                author_name="Aedan",
                text="hello",
            )
        )
        for guild_id, parent_id in ((2, 10), (1, 20), (None, 10), (1, None))
    ]

    assert [outcome.kind for outcome in outcomes] == ["ignored"] * 4
    assert host.requests == []
    assert service.location_allowed(1, 10)
    assert not service.location_allowed(2, 10)
    assert not service.location_allowed(1, 20)
    assert not service.location_allowed(None, 10)


def test_unknown_or_empty_message_is_ignored() -> None:
    host = FakeHost()
    service = make_service(host)
    service.start_scene(100)

    unknown = asyncio.run(
        service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=999,
            author_id=1,
            author_name="Aedan",
            text="hello",
        )
    )
    blank = asyncio.run(
        service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=100,
            author_id=1,
            author_name="Aedan",
            text="   ",
        )
    )

    assert unknown.kind == "ignored"
    assert blank.kind == "ignored"
    assert host.requests == []


def test_rate_limit_per_person_per_minute() -> None:
    now = [0.0]
    host = FakeHost()
    service = make_service(
        host,
        per_user_per_minute=2,
        clock=lambda: now[0],
    )
    service.start_scene(100)

    def send(author_id: int, text: str) -> str:
        outcome = asyncio.run(
            service.handle_message(
                guild_id=1,
                parent_channel_id=10,
                thread_id=100,
                author_id=author_id,
                author_name=f"user-{author_id}",
                text=text,
            )
        )
        return outcome.kind

    assert send(1, "one") == "silence"
    assert send(1, "two") == "silence"
    assert send(1, "three") == "rate_limited"
    assert send(2, "other person") == "silence"
    assert len(host.requests) == 3
    assert host.lines_for(2)[-1]["text"] == "other person"
    assert host.lines_for(0)[-1]["text"] == "one"

    now[0] = 61.0
    assert send(1, "after a minute") == "silence"
    assert len(host.requests) == 4


def test_silence_returns_silence_without_model_reply_line() -> None:
    host = FakeHost([ModelAnswer.silent()])
    service = make_service(host)
    service.start_scene(100)

    first = asyncio.run(
        service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=100,
            author_id=1,
            author_name="Aedan",
            text="are you there?",
        )
    )
    second = asyncio.run(
        service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=100,
            author_id=2,
            author_name="Bryn",
            text="still there?",
        )
    )

    assert first.kind == "silence"
    assert first.text is None
    assert second.kind == "silence"
    assert [line["text"] for line in host.lines_for(1)] == ["are you there?", "still there?"]


def test_host_off_returns_asleep_text() -> None:
    host = FakeHost([HostUnavailable("connection refused")])
    service = make_service(host)
    service.start_scene(100)

    outcome = asyncio.run(
        service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=100,
            author_id=1,
            author_name="Aedan",
            text="hello",
        )
    )

    assert outcome.kind == "asleep"
    assert ASLEEP_TEXT == "The agent is asleep right now"


def test_two_threads_do_not_mix_scenes_or_lines() -> None:
    host = FakeHost(
        [
            ModelAnswer.says("first thread answer"),
            ModelAnswer.says("second thread answer"),
            ModelAnswer.says("first thread again"),
        ]
    )
    service = make_service(host)
    service.start_scene(101)
    service.start_scene(102)
    first_character = OPTIONS.characters[1]
    second_character = OPTIONS.characters[2]
    service.set_zone(101, OPTIONS.zones[0])
    service.set_zone(102, OPTIONS.zones[1])
    service.set_character(101, first_character.name)
    service.set_character(102, second_character.name)
    service.set_scenario(101, preset=OPTIONS.scenarios[0])
    service.set_scenario(102, text="a quiet camp in the woods")
    service.set_channel(101, "group")
    service.set_channel(102, "say")

    async def run() -> list[str]:
        one = await service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=101,
            author_id=1,
            author_name="Aedan",
            text="alpha only",
        )
        two = await service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=102,
            author_id=2,
            author_name="Bryn",
            text="beta only",
        )
        three = await service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=101,
            author_id=3,
            author_name="Cora",
            text="alpha follow-up",
        )
        return [one.kind, two.kind, three.kind]

    assert asyncio.run(run()) == ["reply", "reply", "reply"]
    assert host.scene_for(0) == {
        "zone": OPTIONS.zones[0],
        "character": first_character.to_dict(),
        "scenario": OPTIONS.scenarios[0],
        "channel": "group",
    }
    assert host.scene_for(1)["zone"] == OPTIONS.zones[1]
    assert host.scene_for(1)["character"] == second_character.to_dict()
    assert host.scene_for(1)["scenario"] == "a quiet camp in the woods"
    assert host.scene_for(1)["channel"] == "say"
    assert host.lines_for(0) == [{"who": "Aedan", "channel": "group", "text": "alpha only"}]
    assert host.lines_for(1) == [{"who": "Bryn", "channel": "say", "text": "beta only"}]
    assert [line["text"] for line in host.lines_for(2)] == [
        "alpha only",
        "first thread answer",
        "alpha follow-up",
    ]
    assert all("beta only" not in line["text"] for line in host.lines_for(2))
    assert all("second thread answer" not in line["text"] for line in host.lines_for(2))


def test_only_last_fifteen_lines_are_sent() -> None:
    host = FakeHost()
    service = make_service(host)
    service.start_scene(100)

    async def run() -> None:
        for number in range(1, 21):
            await service.handle_message(
                guild_id=1,
                parent_channel_id=10,
                thread_id=100,
                author_id=number,
                author_name="Aedan",
                text=f"line {number}",
            )

    asyncio.run(run())

    assert len(host.requests) == 20
    assert [line["text"] for line in host.lines_for(19)] == [
        f"line {number}" for number in range(6, 21)
    ]
    assert all(set(line) == {"who", "channel", "text"} for line in host.lines_for(19))


def test_one_answer_at_a_time() -> None:
    class SlowHost(FakeHost):
        def __init__(self) -> None:
            super().__init__()
            self.active = 0
            self.max_active = 0

        async def reply(
            self,
            scene: dict[str, object],
            lines: list[dict[str, str]],
        ) -> ModelAnswer:
            self.active += 1
            self.max_active = max(self.max_active, self.active)
            await asyncio.sleep(0.01)
            self.active -= 1
            return await super().reply(scene, lines)

    host = SlowHost()
    service = ChatService(
        options=OPTIONS,
        host=host,
        guild_id=1,
        allowed_channel_ids=(10,),
        per_user_per_minute=100,
    )
    service.start_scene(101)
    service.start_scene(102)

    async def run() -> None:
        await asyncio.gather(
            service.handle_message(
                guild_id=1,
                parent_channel_id=10,
                thread_id=101,
                author_id=1,
                author_name="Aedan",
                text="one",
            ),
            service.handle_message(
                guild_id=1,
                parent_channel_id=10,
                thread_id=102,
                author_id=2,
                author_name="Bryn",
                text="two",
            ),
        )

    asyncio.run(run())

    assert host.max_active == 1
    assert len(host.requests) == 2


def test_scene_commands_settings_events_and_reset() -> None:
    host = FakeHost()
    service = make_service(host)
    with pytest.raises(SceneError):
        service.set_zone(999, OPTIONS.zones[0])

    service.start_scene(100)
    assert OPTIONS.zones[0] in service.show_scene(100)
    service.set_zone(100, OPTIONS.zones[2])
    profile = service.set_character(100, OPTIONS.characters[3].name)
    service.set_scenario(100, preset=OPTIONS.scenarios[4])
    service.set_channel(100, "ooc")

    shown = service.show_scene(100)
    assert f"Zone: {OPTIONS.zones[2]}" in shown
    assert profile.name in shown
    assert profile.race in shown
    assert profile.character_class in shown
    assert f"level {profile.level}" in shown
    assert profile.manner in shown
    assert f"Scenario: {OPTIONS.scenarios[4]}" in shown
    assert "Channel: ooc" in shown

    service.set_scenario(100, text="  a custom scene  ")
    assert "Scenario: a custom scene" in service.show_scene(100)
    service.set_scenario(100, text="x" * 300)
    with pytest.raises(SceneError):
        service.set_scenario(100, text="x" * 301)
    with pytest.raises(SceneError):
        service.set_scenario(100, preset=OPTIONS.scenarios[0], text="own text")
    with pytest.raises(SceneError):
        service.set_scenario(100)
    with pytest.raises(SceneError):
        service.set_scenario(100, text="   ")
    with pytest.raises(SceneError):
        service.set_scenario(100, preset="not a listed scenario")
    with pytest.raises(SceneError):
        service.set_zone(100, "Nowhere")
    with pytest.raises(SceneError):
        service.set_character(100, "Nobody")
    with pytest.raises(SceneError):
        service.set_channel(100, "whisper")

    event_text = service.add_event(100, "  two goblins come down the stairs  ")
    assert event_text == "two goblins come down the stairs"
    outcome = asyncio.run(
        service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=100,
            author_id=1,
            author_name="Aedan",
            text="look out",
        )
    )
    assert outcome.kind == "silence"
    assert host.lines_for(0) == [
        {
            "who": "Event",
            "channel": "ooc",
            "text": "two goblins come down the stairs",
        },
        {"who": "Aedan", "channel": "ooc", "text": "look out"},
    ]

    service.reset_scene(100)
    shown = service.show_scene(100)
    assert f"Zone: {OPTIONS.zones[0]}" in shown
    assert f"Character: {OPTIONS.characters[0].name}" in shown
    assert f"Scenario: {OPTIONS.scenarios[0]}" in shown
    assert "Channel: group" in shown
    before = len(host.requests)
    asyncio.run(
        service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=100,
            author_id=2,
            author_name="Bryn",
            text="fresh start",
        )
    )
    assert len(host.requests) == before + 1
    assert [line["text"] for line in host.lines_for(before)] == ["fresh start"]


def test_event_validation() -> None:
    service = make_service(FakeHost())
    with pytest.raises(SceneError):
        service.add_event(1, "no scene")
    service.start_scene(100)
    with pytest.raises(SceneError):
        service.add_event(100, "   ")
    with pytest.raises(SceneError):
        service.add_event(100, "x" * 301)
