"""Model host contract and loopback HTTP client."""

from __future__ import annotations

import asyncio
import http.client
import json
from dataclasses import dataclass
from typing import Protocol
from urllib.parse import urlparse
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


class HostUnavailable(RuntimeError):
    """Raised when the model host cannot be reached or answers badly."""


@dataclass(frozen=True)
class ModelAnswer:
    text: str | None = None
    silence: bool = False

    @classmethod
    def silent(cls) -> ModelAnswer:
        return cls(silence=True)

    @classmethod
    def says(cls, text: str) -> ModelAnswer:
        return cls(text=text)


class ModelHost(Protocol):
    async def reply(
        self,
        scene: dict[str, object],
        lines: list[dict[str, object]],
    ) -> ModelAnswer: ...


class _NoRedirect(HTTPRedirectHandler):
    """Stay on the loopback address. A redirect counts as the host being off."""

    def redirect_request(self, *args: object, **kwargs: object) -> None:
        return None


class HttpModelClient:
    def __init__(self, base_url: str, timeout: float = 30.0) -> None:
        parsed = urlparse(base_url)
        if parsed.scheme != "http" or parsed.hostname != "127.0.0.1":
            raise ValueError("model host must be http://127.0.0.1:<port>")
        self.url = base_url.rstrip("/") + "/reply"
        self.timeout = timeout
        self._opener = build_opener(ProxyHandler({}), _NoRedirect())

    async def reply(self, scene: dict[str, object], lines: list[dict[str, object]]) -> ModelAnswer:
        payload = {"scene": scene, "lines": lines}
        return await asyncio.to_thread(self._post, payload)

    def _post(self, payload: dict[str, object]) -> ModelAnswer:
        data = json.dumps(payload).encode("utf-8")
        request = Request(
            self.url,
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with self._opener.open(request, timeout=self.timeout) as response:
                status = response.status
                body = response.read()
        except (OSError, TimeoutError, http.client.HTTPException) as exc:
            raise HostUnavailable("model host request failed") from exc
        if status != 200:
            raise HostUnavailable(f"model host returned HTTP {status}")
        try:
            decoded = json.loads(body.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise HostUnavailable("model host returned invalid JSON") from exc
        if not isinstance(decoded, dict):
            raise HostUnavailable("model host answer must be an object")
        if decoded.get("silence") is True:
            return ModelAnswer.silent()
        text = decoded.get("text")
        if isinstance(text, str):
            stripped = text.strip()
            if stripped:
                return ModelAnswer.says(stripped)
            return ModelAnswer.silent()
        raise HostUnavailable("model host answer needs text or silence")
