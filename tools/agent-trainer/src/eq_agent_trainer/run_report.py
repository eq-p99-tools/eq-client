"""Per-run counters and final host measurements, outside the policy input."""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any


@dataclass(slots=True)
class RolloutCounts:
    kept: int = 0
    stale: int = 0
    all_fallback: int = 0
    valid_steps: int = 0
    fallback_steps: int = 0
    reward_sum: float = 0.0

    def summary(self, emitted: int) -> dict[str, Any]:
        dropped = {
            "stale": self.stale,
            "all_fallback": self.all_fallback,
            "shutdown": emitted - self.kept - self.stale - self.all_fallback,
        }
        return {
            "kept": self.kept,
            "dropped": sum(dropped.values()),
            "dropped_by_reason": dropped,
            "valid_steps": self.valid_steps,
            "fallback_steps": self.fallback_steps,
            "reward_sum": self.reward_sum,
        }


def _count(value: object) -> int:
    if type(value) is not int or value < 0:
        raise ValueError("expected nonnegative integer")
    return value


def host_summary(path: Path | None) -> dict[str, Any]:
    """Only a complete host report can establish elapsed time and the group totals."""
    missing = dict.fromkeys(
        (
            "model_share",
            "deaths_per_hour",
            "wipes_per_hour",
            "kills_per_hour",
            "group_experience_per_hour",
        )
    )
    if path is None or not path.exists():
        return {**missing, "host_status": "missing", "experience_status": "missing"}
    try:
        host = json.loads(path.read_text(encoding="utf-8"))
        if type(host["version"]) is not int or host["version"] != 1:
            raise ValueError("unsupported report")
        slots = host["slots"]
        expected = _count(host["expected_slots"])
        duration = _count(host["duration_ms"])
        if not duration or not 1 <= expected <= 32 or len(slots) != expected:
            raise ValueError("incomplete run")
        if {_count(s["slot"]) for s in slots} != set(range(1, expected + 1)):
            raise ValueError("unexpected slots")
        decisions = model = kills = deaths = xp = 0
        complete = True
        recovery = []
        for slot in slots:
            n, used = _count(slot["decisions"]), _count(slot["model_decisions"])
            if used > n:
                raise ValueError("too many decisions")
            decisions += n
            model += used
            kills += _count(slot["kills"])
            rises = slot.get("experience_rises")
            if rises is None:
                complete = False
            else:
                xp += _count(rises)
            for death in slot["deaths"]:
                deaths += 1
                delay = death["next_blow_ms"]
                recovery.append(
                    {
                        "slot": slot["slot"],
                        "at_ms": _count(death["at_ms"]),
                        "next_blow_ms": None if delay is None else _count(delay),
                    }
                )
        wipes = _count(host["wipes"])
        factor = 3_600_000 / duration
        return {
            "host_status": "ok",
            "duration_ms": duration,
            "decisions": decisions,
            "model_decisions": model,
            "model_share": model / decisions if decisions else None,
            "deaths": deaths,
            "deaths_per_hour": deaths * factor,
            "recovery": recovery,
            "wipes": wipes,
            "wipes_per_hour": wipes * factor,
            "kills": kills,
            "kills_per_hour": kills * factor,
            "experience_status": "ok" if complete else "missing",
            "group_experience_per_hour": xp * factor if complete else None,
        }
    except (OSError, ValueError, KeyError, TypeError, OverflowError) as exc:
        return {
            **missing,
            "host_status": "invalid",
            "host_error": str(exc),
            "experience_status": "missing",
        }
