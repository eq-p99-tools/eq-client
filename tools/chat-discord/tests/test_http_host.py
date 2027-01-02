"""Tests against a made-up loopback model host speaking POST /reply."""

from __future__ import annotations

import asyncio
import json
import socket
import threading
from collections.abc import Iterator
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from eq_chat_discord.host import HttpModelClient
from eq_chat_discord.models import AgentAction, AgentLine
from eq_chat_discord.service import ChatService
from tests.helpers import OPTIONS, make_service


@contextmanager
def fake_model_host(
    responses: list[tuple[int, object]],
) -> Iterator[tuple[str, list[dict[str, object]]]]:
    requests: list[dict[str, object]] = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length).decode("utf-8"))
            requests.append({"path": self.path, "body": body})
            status, answer = responses.pop(0)
            payload = json.dumps(answer).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, fmt: str, *args: object) -> None:
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_address[1]}", requests
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def test_post_reply_contract_and_mentions_in_answer() -> None:
    with fake_model_host([(200, {"lines": [{"channel": "group", "text": "@everyone hello"}]})]) as (
        url,
        requests,
    ):
        client = HttpModelClient(url, timeout=2.0)
        service = ChatService(
            options=OPTIONS,
            host=client,
            guild_id=1,
            allowed_channel_ids=(10,),
            per_user_per_minute=100,
        )
        service.start_scene(100)
        outcome = asyncio.run(
            service.handle_message(
                guild_id=1,
                parent_channel_id=10,
                thread_id=100,
                author_id=1,
                author_name="Aedan",
                text="hello there",
            )
        )

    assert outcome.kind == "reply"
    assert outcome.text == "@everyone hello"
    assert len(requests) == 1
    request = requests[0]
    assert request["path"] == "/reply"
    body = request["body"]
    assert isinstance(body, dict)
    assert set(body) == {"scene", "lines"}
    assert body["scene"] == {
        "zone": OPTIONS.zones[0],
        "character": OPTIONS.characters[0].to_dict(),
        "scenario": OPTIONS.scenarios[0],
        "channel": "group",
        "role": OPTIONS.characters[0].role,
    }
    assert body["scene"]["role"] == "tank"
    lines = body["lines"]
    assert isinstance(lines, list)
    assert len(lines) == 1
    line = lines[0]
    assert isinstance(line, dict)
    ts = line.pop("ts")
    assert isinstance(ts, int | float)
    assert ts > 0
    assert line == {"who": "Aedan", "kind": "player", "channel": "group", "text": "hello there"}


def test_json_silence_answer() -> None:
    with fake_model_host([(200, {"silence": True})]) as (url, requests):
        service = ChatService(
            options=OPTIONS,
            host=HttpModelClient(url, timeout=2.0),
            guild_id=1,
            allowed_channel_ids=(10,),
            per_user_per_minute=100,
        )
        service.start_scene(100)
        outcome = asyncio.run(
            service.handle_message(
                guild_id=1,
                parent_channel_id=10,
                thread_id=100,
                author_id=1,
                author_name="Aedan",
                text="quiet?",
            )
        )

    assert outcome.kind == "silence"
    assert len(requests) == 1


def test_bad_http_status_and_malformed_answer_mean_host_off() -> None:
    responses = [
        (500, {"lines": [{"channel": "group", "text": "ignored"}]}),
        (200, {"nothing": "useful"}),
        (200, {"lines": []}),
    ]
    with fake_model_host(responses) as (url, _requests):
        service = make_service(HttpModelClient(url, timeout=2.0), per_user_per_minute=100)
        service.start_scene(100)
        outcomes = [
            asyncio.run(
                service.handle_message(
                    guild_id=1,
                    parent_channel_id=10,
                    thread_id=100,
                    author_id=index,
                    author_name="Aedan",
                    text=f"message {index}",
                )
            )
            for index in range(1, 4)
        ]

    assert [outcome.kind for outcome in outcomes] == ["asleep", "asleep", "silence"]
    assert [outcome.text for outcome in outcomes] == [None, None, None]


def test_unreachable_loopback_host_returns_asleep() -> None:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    client = HttpModelClient(f"http://127.0.0.1:{port}", timeout=0.5)
    service = make_service(client)
    service.start_scene(100)

    outcome = asyncio.run(
        service.handle_message(
            guild_id=1,
            parent_channel_id=10,
            thread_id=100,
            author_id=1,
            author_name="Aedan",
            text="are you awake?",
        )
    )

    assert outcome.kind == "asleep"


def test_client_refuses_non_loopback_url() -> None:
    for url in ("http://127.0.0.2:8765", "http://localhost:8765", "https://127.0.0.1:8765"):
        try:
            HttpModelClient(url)
        except ValueError:
            continue
        raise AssertionError(f"expected refusal for {url}")


def test_http_client_ignores_proxy_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("HTTP_PROXY", "http://127.0.0.1:1")
    monkeypatch.setenv("http_proxy", "http://127.0.0.1:1")
    with fake_model_host([(200, {"lines": [{"channel": "group", "text": "direct"}]})]) as (
        url,
        _requests,
    ):
        client = HttpModelClient(url, timeout=2.0)
        answer = asyncio.run(client.reply({"zone": "High Keep"}, []))

    assert answer.lines == (AgentLine("group", "direct"),)


def test_new_answer_lines_actions_limits_and_unknowns() -> None:
    answer = {
        "lines": [
            {"channel": "group", "text": "  sure one sec  "},
            {"channel": "shout", "text": "anyone at goblins in hk?"},
            {"channel": "whisper", "text": "bad channel"},
            {"channel": "say", "text": "third"},
            {"channel": "guild", "text": "fourth"},
        ],
        "actions": [
            {"do": "fly", "value": "high"},
            {"do": "role", "value": "boss"},
            {"do": "role", "value": "puller"},
            {"do": "who", "value": "  goblins   at the camp  "},
            {"do": "cast", "value": "x" * 80},
            {"do": "pulls", "value": "go"},
            {"do": "rest", "value": "sit"},
        ],
    }
    with fake_model_host([(200, answer)]) as (url, _requests):
        service = ChatService(
            options=OPTIONS,
            host=HttpModelClient(url, timeout=2.0),
            guild_id=1,
            allowed_channel_ids=(10,),
            per_user_per_minute=100,
        )
        service.start_scene(100)
        outcome = asyncio.run(
            service.handle_message(
                guild_id=1,
                parent_channel_id=10,
                thread_id=100,
                author_id=1,
                author_name="Aedan",
                text="shout and pull",
            )
        )

    assert outcome.kind == "reply"
    assert outcome.lines == (
        AgentLine("group", "sure one sec"),
        AgentLine("shout", "anyone at goblins in hk?"),
        AgentLine("say", "third"),
    )
    assert outcome.actions == (
        AgentAction("role", "puller"),
        AgentAction("who", "goblins at the camp"),
        AgentAction("cast", "x" * 60),
    )
