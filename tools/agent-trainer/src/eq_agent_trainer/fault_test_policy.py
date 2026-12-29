"""Standalone loopback-only scheduled fault-injection test policy server.

Clearly isolated test tool — NEVER the default of `eq_agent_trainer.serve` and requires
no trained neural weights. Serves simple, valid, predictable melee decisions over
loopback MessagePack IPC while executing the 6-agent live IPC soak and fault schedule:

- First 300 s (5 min): normal clean 10 Hz traffic (starts on first eligible full batch).
- Next 10 × 60 s windows, injecting at +10 s, +25 s, +40 s on eligible full batches:
  1. `delay_100ms`         — hold reply 100 ms (>80 ms deadline)
  2. `delay_350ms_moving`  — hold reply 350 ms during active movement (>300 ms steer expiry)
  3. `drop_reply`          — drop one reply
  4. `duplicate_reply`     — send the same valid reply frame twice
  5. `stale_tick`          — replay a real earlier tick reply (lower `tick_id`)
  6. `reorder_n_after_n1`  — hold real reply N and send it *after* real reply N+1
  7. `previous_session`    — send a reply stamped with a *real* prior `session_id`
                             (from live observed history or `--prior-eqtraj`; never invented)
  8. `stale_epoch`         — send a reply stamped with a lower `control_epoch`
  9. `close_connection`    — close the TCP connection (requires reconnect + clean traffic first)
  10. `withhold_2200ms`    — withhold all replies for 2.2 s (triggers batch watchdog)

Records split per-step p50/p95/p99 timings by batch size and writes a structured JSONL
fault log (`tick_id`, `control_epoch`, `session_id`, `agent_id`, fault kind, outcome)
with zero credentials, player names, chat, or raw observation frames.
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import dataclasses
import json
import logging
import math
import os
import select
import socket
import struct
import time
from collections import defaultdict
from collections.abc import Awaitable, Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import IO, Any

import msgpack

from eq_agent_trainer.constants import MAX_IPC_FRAME_BYTES, OBS_SCHEMA_VERSION, PROTOCOL_VERSION
from eq_agent_trainer.contract import (
    ActionBatch,
    AgentActionReply,
    AgentIntent,
    AgentStepInput,
    CombatIntent,
    LocomotionIntent,
    TargetAction,
    TickBatch,
    decode_msgpack,
    encode_msgpack,
    pack_length_prefixed,
)
from eq_agent_trainer.dataset import read_eqtraj_checked

LOGGER = logging.getLogger(__name__)
_FRAME_HEADER = struct.Struct(">I")
_LOOPBACK_HOSTS = frozenset({"127.0.0.1", "::1", "localhost"})
TEST_POLICY_VERSION = 0

FAULT_WINDOWS: tuple[str, ...] = (
    "delay_100ms",
    "delay_350ms_moving",
    "drop_reply",
    "duplicate_reply",
    "stale_tick",
    "reorder_n_after_n1",
    "previous_session",
    "stale_epoch",
    "close_connection",
    "withhold_2200ms",
)


@dataclass(frozen=True, slots=True)
class FaultScheduleConfig:
    """Timing and threshold parameters for the scheduled fault test policy."""

    baseline_sec: float = 300.0
    window_sec: float = 60.0
    inject_offsets_sec: tuple[float, ...] = (10.0, 25.0, 40.0)
    min_batch_size: int = 6
    delay_short_ms: float = 100.0
    delay_moving_ms: float = 350.0
    withhold_sec: float = 2.2
    active_speed_threshold: float = 0.5
    await_session_relaunch: bool = False

    def __post_init__(self) -> None:
        if self.baseline_sec < 0.0:
            raise ValueError("baseline_sec must be >= 0")
        if self.window_sec <= 0.0:
            raise ValueError("window_sec must be > 0")
        if self.min_batch_size < 1:
            raise ValueError("min_batch_size must be >= 1")
        if not self.inject_offsets_sec:
            raise ValueError("inject_offsets_sec must be non-empty")
        for off in self.inject_offsets_sec:
            if off < 0.0 or off >= self.window_sec:
                raise ValueError(f"inject offset {off} must lie in [0, {self.window_sec})")


def load_prior_sessions_from_eqtraj(paths: Sequence[Path | str]) -> dict[int, list[int]]:
    """Extract real previously observed `(agent_id -> [session_id, ...])` from `.eqtraj` files."""
    by_agent: dict[int, list[int]] = defaultdict(list)
    seen: dict[int, set[int]] = defaultdict(set)
    for raw_path in paths:
        res = read_eqtraj_checked(raw_path)
        for frame in res.frames:
            aid = int(frame.agent_id)
            sid = int(frame.session_id)
            if sid not in seen[aid]:
                seen[aid].add(sid)
                by_agent[aid].append(sid)
    return {aid: list(sids) for aid, sids in by_agent.items()}


def _clamp(val: float, lo: float, hi: float) -> float:
    return max(lo, min(hi, val))


def _relative_turn(dx: float, dy: float, heading_units: float) -> float:
    """Compute bounded [-0.5, 0.5] clockwise turn command toward `(dx, dy)` in EQ heading space.

    Matches `crates/eq-client-axes/src/lib.rs` (`+X` west, `+Y` north, heading 0 = `+Y`,
    128 = `+X`, 512 = full counter-clockwise turn), `crates/eq-client-agent/src/obs.rs`
    (`relative_bearing`: positive clockwise/right, negative counter-clockwise/left), and
    `crates/eq-client-agent/src/steering.rs` (`Steering::direct`: positive `turn` decreases
    heading, turning right).
    """
    if abs(dx) < 1e-4 and abs(dy) < 1e-4:
        return 0.0
    desired_rad = math.atan2(dx, dy)
    self_rad = (heading_units / 512.0) * math.tau
    diff = math.atan2(math.sin(self_rad - desired_rad), math.cos(self_rad - desired_rad))
    return _clamp(diff / math.pi, -0.5, 0.5)


class DeterministicTestPolicy:
    """Predictable zero-model melee policy returning valid bounded movement & discrete actions."""

    def decide_step(
        self,
        step: AgentStepInput,
        *,
        encourage_movement: bool = False,
    ) -> tuple[AgentActionReply | None, bool]:
        """Produce one deterministic `AgentActionReply` and whether the agent is actively moving."""
        obs = step.obs
        if any(ev.kind == "SelfDied" for ev in obs.events):
            return None, False

        self_pos = obs.self_state.pos
        self_vel = obs.self_state.vel
        speed = math.hypot(self_vel[0], self_vel[1])
        standing = obs.self_state.posture == "Standing"

        # 1. Pick eligible live target (preserve valid current target; otherwise pick nearest)
        cur_target = obs.target
        cur_valid = (
            cur_target is not None
            and cur_target.attackable
            and cur_target.goal_authorized
            and (cur_target.hp_pct is None or cur_target.hp_pct > 0)
        )

        selected_actor = cur_target if cur_valid else None
        target_action: TargetAction | None = None
        if selected_actor is None:
            candidates = [
                a
                for a in obs.nearby
                if a.kind == "Npc"
                and a.attackable
                and a.goal_authorized
                and (a.hp_pct is None or a.hp_pct > 0)
            ]
            if candidates:
                best = min(
                    candidates,
                    key=lambda a: (
                        math.hypot(a.pos[0] - self_pos[0], a.pos[1] - self_pos[1]),
                        a.spawn_id,
                    ),
                )
                target_action = TargetAction(
                    kind="Select", spawn_id=best.spawn_id, revision=best.revision
                )
                selected_actor = best

        # 2. Combat actions (respect target-mutation barrier: no AttackOn/ability on switch tick)
        auto_attack: bool | None = None
        ability: str | None = None
        posture: str | None = None

        if selected_actor is not None:
            if not standing:
                posture = "Stand"
            if target_action is None:
                if not obs.self_state.auto_attack_on and standing:
                    auto_attack = True
                elif selected_actor.in_melee_range and standing:
                    ability = self._pick_ready_ability(step)
        elif obs.self_state.auto_attack_on:
            auto_attack = False

        # 3. Bounded predictable locomotion
        locomotion = LocomotionIntent(kind="Idle")
        if selected_actor is not None and not selected_actor.in_melee_range and standing:
            dx = selected_actor.pos[0] - self_pos[0]
            dy = selected_actor.pos[1] - self_pos[1]
            turn = _relative_turn(dx, dy, obs.self_state.heading)
            locomotion = LocomotionIntent(kind="Steer", forward=0.75, strafe=0.0, turn=turn)
        elif obs.goal.kind == "HoldCamp" and standing and selected_actor is None:
            dx = obs.goal.x - self_pos[0]
            dy = obs.goal.y - self_pos[1]
            dist = math.hypot(dx, dy)
            camp_r = max(8.0, float(obs.goal.radius or 20.0))
            if dist > camp_r * 0.5:
                turn = _relative_turn(dx, dy, obs.self_state.heading)
                locomotion = LocomotionIntent(kind="Steer", forward=0.6, strafe=0.0, turn=turn)
            elif encourage_movement:
                # Tiny bounded in-camp step so delay_350ms_moving always exercises steering expiry
                # without leaving camp safety bounds.
                direction = 0.35 if (step.tick_id // 10) % 2 == 0 else -0.35
                locomotion = LocomotionIntent(kind="Steer", forward=direction, strafe=0.0, turn=0.0)
        elif encourage_movement and standing and selected_actor is None:
            direction = 0.35 if (step.tick_id // 10) % 2 == 0 else -0.35
            locomotion = LocomotionIntent(kind="Steer", forward=direction, strafe=0.0, turn=0.0)

        intent = AgentIntent(
            locomotion=locomotion,
            combat=CombatIntent(
                target=target_action,
                auto_attack=auto_attack,
                ability=ability,
                posture=posture,  # type: ignore[arg-type]
            ),
        )
        reply = AgentActionReply(
            agent_id=step.agent_id,
            session_id=step.session_id,
            control_epoch=step.control_epoch,
            tick_id=step.tick_id,
            policy_version=TEST_POLICY_VERSION,
            intent=intent,
        )
        moving = locomotion.kind != "Idle" or speed > 0.5
        return reply, moving

    @staticmethod
    def _pick_ready_ability(step: AgentStepInput) -> str | None:
        obs = step.obs
        ready = {ab.ability for ab in obs.self_state.abilities if ab.has_skill and ab.ready}
        if not ready:
            return None
        if (
            obs.goal.role == "MainTank"
            and "Taunt" in ready
            and obs.target is not None
            and obs.target.hitting_group_member is not None
        ):
            return "Taunt"
        for preferred in (
            "Kick",
            "Bash",
            "FlyingKick",
            "RoundKick",
            "TigerClaw",
            "EagleStrike",
            "DragonPunch",
            "Frenzy",
            "Taunt",
        ):
            if preferred in ready:
                return preferred
        return None

    def decide_batch(
        self,
        tick_batch: TickBatch,
        *,
        encourage_movement: bool = False,
    ) -> tuple[ActionBatch, bool]:
        """Produce an `ActionBatch` for all live agents in `tick_batch`."""
        replies: list[AgentActionReply] = []
        any_moving = False
        for step in tick_batch.steps:
            rep, moving = self.decide_step(step, encourage_movement=encourage_movement)
            if rep is not None:
                replies.append(rep)
            if moving:
                any_moving = True
        return (
            ActionBatch(
                protocol_version=PROTOCOL_VERSION,
                schema_version=OBS_SCHEMA_VERSION,
                batch_tick_id=tick_batch.batch_tick_id,
                actions=tuple(replies),
            ),
            any_moving,
        )


def _percentile(sorted_vals: Sequence[float], pct: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return float(sorted_vals[0])
    pos = (pct / 100.0) * (len(sorted_vals) - 1)
    lo = math.floor(pos)
    hi = math.ceil(pos)
    if lo == hi:
        return float(sorted_vals[lo])
    frac = pos - lo
    return float(sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac)


def _summarize_samples(samples: Sequence[float]) -> dict[str, float | int]:
    if not samples:
        return {"count": 0, "p50": 0.0, "p95": 0.0, "p99": 0.0, "min": 0.0, "max": 0.0}
    ordered = sorted(samples)
    return {
        "count": len(ordered),
        "p50": round(_percentile(ordered, 50.0), 4),
        "p95": round(_percentile(ordered, 95.0), 4),
        "p99": round(_percentile(ordered, 99.0), 4),
        "min": round(ordered[0], 4),
        "max": round(ordered[-1], 4),
    }


@dataclass(slots=True)
class _BatchSizeMetrics:
    decode_ms: list[float] = field(default_factory=list)
    policy_ms: list[float] = field(default_factory=list)
    encode_ms: list[float] = field(default_factory=list)
    serialization_ms: list[float] = field(default_factory=list)
    socket_write_ms: list[float] = field(default_factory=list)
    server_total_ms: list[float] = field(default_factory=list)


class SplitTimingTracker:
    """Accumulates split server-side per-step timings grouped by batch size."""

    def __init__(self) -> None:
        self._by_size: dict[int, _BatchSizeMetrics] = defaultdict(_BatchSizeMetrics)
        self.batches_by_size: dict[int, int] = defaultdict(int)
        self.clean_batches: int = 0
        self.faulted_batches: int = 0
        self.queued_behind_delay_batches: int = 0
        self.dropped_or_withheld_batches: int = 0

    def record_batch_size(self, batch_size: int) -> None:
        self.batches_by_size[int(batch_size)] += 1

    def record_clean_timing(
        self,
        batch_size: int,
        *,
        decode_ms: float,
        policy_ms: float,
        encode_ms: float,
        socket_write_ms: float,
        server_total_ms: float | None = None,
    ) -> None:
        m = self._by_size[int(batch_size)]
        ser_ms = decode_ms + encode_ms
        total_ms = (
            server_total_ms if server_total_ms is not None else ser_ms + policy_ms + socket_write_ms
        )
        m.decode_ms.append(decode_ms)
        m.policy_ms.append(policy_ms)
        m.encode_ms.append(encode_ms)
        m.serialization_ms.append(ser_ms)
        m.socket_write_ms.append(socket_write_ms)
        m.server_total_ms.append(total_ms)
        self.clean_batches += 1

    def summary(self) -> dict[str, Any]:
        timings: dict[str, Any] = {}
        for bsize in sorted(self._by_size):
            m = self._by_size[bsize]
            timings[str(bsize)] = {
                "count": len(m.server_total_ms),
                "decode_ms": _summarize_samples(m.decode_ms),
                "policy_ms": _summarize_samples(m.policy_ms),
                "encode_ms": _summarize_samples(m.encode_ms),
                "serialization_ms": _summarize_samples(m.serialization_ms),
                "socket_write_ms": _summarize_samples(m.socket_write_ms),
                "server_total_ms": _summarize_samples(m.server_total_ms),
            }
        return {
            "batches_by_size": {str(k): v for k, v in sorted(self.batches_by_size.items())},
            "clean_batches": self.clean_batches,
            "faulted_batches": self.faulted_batches,
            "queued_behind_delay_batches": self.queued_behind_delay_batches,
            "dropped_or_withheld_batches": self.dropped_or_withheld_batches,
            "timings_ms_by_batch_size": timings,
        }


@dataclass(frozen=True, slots=True)
class DispatchPlan:
    """Exact wire operations the server must execute for one incoming `TickBatch`."""

    replies_to_send: tuple[ActionBatch, ...]
    delay_ms: float = 0.0
    close_connection: bool = False
    is_faulted: bool = False
    dropped_or_withheld: bool = False
    fault_window: str | None = None


class FaultScheduleController:
    """Deterministic state machine driving the 10-window IPC fault-injection schedule."""

    def __init__(
        self,
        config: FaultScheduleConfig | None = None,
        *,
        clock: Callable[[], float] = time.monotonic,
        prior_sessions_by_agent: dict[int, Sequence[int]] | None = None,
        fault_log_path: Path | str | None = None,
    ) -> None:
        self.config = config or FaultScheduleConfig()
        if self.config.await_session_relaunch and prior_sessions_by_agent:
            raise ValueError(
                "await_session_relaunch cannot be combined with prior_sessions_by_agent "
                "(--prior-eqtraj); choose one source of prior session IDs"
            )
        self._clock = clock
        self._fault_log_path = Path(fault_log_path) if fault_log_path is not None else None
        self._start_time: float | None = None

        # Per-agent real identity histories (never fabricated)
        self._current_session: dict[int, int] = {}
        self._prior_sessions: dict[int, list[int]] = defaultdict(list)
        if prior_sessions_by_agent:
            for aid, sids in prior_sessions_by_agent.items():
                for sid in sids:
                    if int(sid) not in self._prior_sessions[int(aid)]:
                        self._prior_sessions[int(aid)].append(int(sid))

        self._current_epoch: dict[tuple[int, int], int] = {}
        self._prior_epochs: dict[tuple[int, int], list[int]] = defaultdict(list)

        # Cached real replies for stale_tick replay & true N-after-N+1 swapping
        self._last_clean_reply: ActionBatch | None = None
        self._held_reorder_reply: tuple[int, ActionBatch, float, float] | None = None

        # Scheduled slot tracking: (window_idx, slot_idx) -> handled
        self._consumed_slots: set[tuple[int, int]] = set()
        self._withhold_until: float | None = None

        # Reconnect + clean traffic gate (for close_connection & withhold_2200ms)
        self._require_new_conn_after_id: int | None = None
        self._clean_batches_on_current_conn: int = 0
        self._last_conn_id: int | None = None

        self.fault_events: list[dict[str, Any]] = []
        self._window_stats: dict[str, dict[str, int]] = {
            w: {"injected": 0, "skipped": 0} for w in FAULT_WINDOWS
        }

    @property
    def is_armed(self) -> bool:
        """True once the timed schedule clock has started."""
        return self._start_time is not None

    @property
    def elapsed_sec(self) -> float:
        if self._start_time is None:
            return 0.0
        return max(0.0, self._clock() - self._start_time)

    def current_window(self) -> tuple[int, str, float] | None:
        """Return `(1-based window_index, window_name, offset_in_window)` or `None`."""
        if self._start_time is None:
            return None
        elapsed = self.elapsed_sec
        if elapsed < self.config.baseline_sec:
            return None
        after = elapsed - self.config.baseline_sec
        idx = int(after // self.config.window_sec)
        if idx >= len(FAULT_WINDOWS):
            return None
        offset = after - idx * self.config.window_sec
        return idx + 1, FAULT_WINDOWS[idx], offset

    def should_encourage_movement(self) -> bool:
        """True during window 2 (`delay_350ms_moving`) so camp-idle characters step safely."""
        win = self.current_window()
        return win is not None and win[1] == "delay_350ms_moving"

    def on_new_connection(self, conn_id: int) -> None:
        self._last_conn_id = conn_id
        self._clean_batches_on_current_conn = 0
        self._held_reorder_reply = None

    def _observe_identities(self, tick_batch: TickBatch) -> None:
        for step in tick_batch.steps:
            aid = int(step.agent_id)
            sid = int(step.session_id)
            ep = int(step.control_epoch)
            prev_sid = self._current_session.get(aid)
            if (
                prev_sid is not None
                and prev_sid != sid
                and prev_sid not in self._prior_sessions[aid]
            ):
                self._prior_sessions[aid].append(prev_sid)
            self._current_session[aid] = sid

            key = (aid, sid)
            prev_ep = self._current_epoch.get(key)
            if prev_ep is not None and prev_ep != ep and prev_ep not in self._prior_epochs[key]:
                self._prior_epochs[key].append(prev_ep)
            self._current_epoch[key] = ep

    def _record_fault(
        self,
        *,
        window_index: int,
        window_name: str,
        slot_offset_sec: float,
        outcome: str,
        conn_id: int,
        tick_batch: TickBatch,
        detail: dict[str, Any],
    ) -> None:
        entry = {
            "ts_unix_ms": int(time.time() * 1000),
            "elapsed_sec": round(self.elapsed_sec, 3),
            "window_index": window_index,
            "window_name": window_name,
            "slot_offset_sec": slot_offset_sec,
            "outcome": outcome,
            "conn_id": conn_id,
            "batch_tick_id": int(tick_batch.batch_tick_id),
            "batch_size": len(tick_batch.steps),
            "agents": [
                {
                    "agent_id": int(s.agent_id),
                    "session_id": int(s.session_id),
                    "control_epoch": int(s.control_epoch),
                    "episode_id": int(s.episode_id),
                    "tick_id": int(s.tick_id),
                }
                for s in tick_batch.steps
            ],
            "detail": detail,
        }
        self.fault_events.append(entry)
        if outcome == "injected":
            self._window_stats[window_name]["injected"] += 1
        elif outcome.startswith("skipped"):
            self._window_stats[window_name]["skipped"] += 1

        if self._fault_log_path is not None:
            self._fault_log_path.parent.mkdir(parents=True, exist_ok=True)
            with self._fault_log_path.open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(entry, sort_keys=True) + "\n")

    def _all_slots_have_distinct_prior_session(self, tick_batch: TickBatch) -> bool:
        """True iff every slot in `tick_batch` has a recorded earlier distinct `session_id`."""
        return bool(tick_batch.steps) and all(
            any(p != int(s.session_id) for p in self._prior_sessions.get(int(s.agent_id), ()))
            for s in tick_batch.steps
        )

    def plan_dispatch(
        self,
        conn_id: int,
        tick_batch: TickBatch,
        normal_reply: ActionBatch,
        *,
        any_moving: bool,
    ) -> DispatchPlan:
        """Decide the exact wire response (clean or scheduled fault) for `tick_batch`."""
        now = self._clock()
        self._observe_identities(tick_batch)
        is_full = len(tick_batch.steps) >= self.config.min_batch_size

        if self._start_time is None and is_full:
            if self.config.await_session_relaunch:
                if self._all_slots_have_distinct_prior_session(tick_batch):
                    self._start_time = now
                    verified = {
                        str(int(s.agent_id)): {
                            "prior_session_id": [
                                p
                                for p in self._prior_sessions.get(int(s.agent_id), ())
                                if p != int(s.session_id)
                            ][-1],
                            "live_session_id": int(s.session_id),
                        }
                        for s in tick_batch.steps
                    }
                    self._record_fault(
                        window_index=0,
                        window_name="schedule_armed",
                        slot_offset_sec=0.0,
                        outcome="armed_after_relaunch",
                        conn_id=conn_id,
                        tick_batch=tick_batch,
                        detail={"verified_slots": verified},
                    )
            else:
                self._start_time = now

        # 1. If currently inside a 2.2 s withhold blackout, drop everything cleanly
        if self._withhold_until is not None:
            if now < self._withhold_until:
                return DispatchPlan(
                    replies_to_send=(),
                    is_faulted=True,
                    dropped_or_withheld=True,
                    fault_window="withhold_2200ms",
                )
            self._withhold_until = None

        # 2. If a real reply N was held for reorder_n_after_n1, deliver N+1 first then held N!
        if self._held_reorder_reply is not None:
            held_conn_id, held_reply, slot_off, held_batch_tick = self._held_reorder_reply
            self._held_reorder_reply = None
            if held_conn_id == conn_id:
                self._record_fault(
                    window_index=6,
                    window_name="reorder_n_after_n1",
                    slot_offset_sec=slot_off,
                    outcome="injected",
                    conn_id=conn_id,
                    tick_batch=tick_batch,
                    detail={
                        "sent_first_batch_tick_id": int(normal_reply.batch_tick_id),
                        "sent_second_held_batch_tick_id": int(held_batch_tick),
                    },
                )
                self._last_clean_reply = normal_reply
                return DispatchPlan(
                    replies_to_send=(normal_reply, held_reply),
                    is_faulted=True,
                    fault_window="reorder_n_after_n1",
                )

        # 3. Check whether a scheduled fault slot is due on an eligible full batch
        win = self.current_window()
        if win is not None and is_full and normal_reply.actions:
            win_idx, win_name, offset = win
            due_slot = self._next_due_slot(win_idx, offset)
            if due_slot is not None:
                slot_idx, slot_off = due_slot
                plan = self._execute_slot(
                    conn_id=conn_id,
                    win_idx=win_idx,
                    win_name=win_name,
                    slot_idx=slot_idx,
                    slot_off=slot_off,
                    now=now,
                    tick_batch=tick_batch,
                    normal_reply=normal_reply,
                    any_moving=any_moving,
                )
                if plan is not None:
                    return plan

        # 4. Normal clean reply
        if normal_reply.actions:
            self._last_clean_reply = normal_reply
        if conn_id == self._last_conn_id:
            self._clean_batches_on_current_conn += 1
        return DispatchPlan(replies_to_send=(normal_reply,))

    def _next_due_slot(self, win_idx: int, offset: float) -> tuple[int, float] | None:
        for slot_idx, target_off in enumerate(self.config.inject_offsets_sec):
            if (win_idx, slot_idx) not in self._consumed_slots and offset >= target_off:
                return slot_idx, target_off
        return None

    def _execute_slot(
        self,
        *,
        conn_id: int,
        win_idx: int,
        win_name: str,
        slot_idx: int,
        slot_off: float,
        now: float,
        tick_batch: TickBatch,
        normal_reply: ActionBatch,
        any_moving: bool,
    ) -> DispatchPlan | None:
        # Reconnect gate: after close/withhold, wait for a fresh conn_id + >=1 clean batch
        if (
            win_name in ("close_connection", "withhold_2200ms")
            and self._require_new_conn_after_id is not None
            and (
                conn_id <= self._require_new_conn_after_id
                or self._clean_batches_on_current_conn < 1
            )
        ):
            return None

        # Window 2 waits for active movement before firing inside the slot window
        if win_name == "delay_350ms_moving" and not any_moving:
            return None

        self._consumed_slots.add((win_idx, slot_idx))

        if win_name == "delay_100ms":
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={"delay_ms": self.config.delay_short_ms},
            )
            return DispatchPlan(
                replies_to_send=(normal_reply,),
                delay_ms=self.config.delay_short_ms,
                is_faulted=True,
                fault_window=win_name,
            )

        if win_name == "delay_350ms_moving":
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={"delay_ms": self.config.delay_moving_ms, "active_movement": True},
            )
            return DispatchPlan(
                replies_to_send=(normal_reply,),
                delay_ms=self.config.delay_moving_ms,
                is_faulted=True,
                fault_window=win_name,
            )

        if win_name == "drop_reply":
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={"dropped_batch_tick_id": int(tick_batch.batch_tick_id)},
            )
            return DispatchPlan(
                replies_to_send=(),
                is_faulted=True,
                dropped_or_withheld=True,
                fault_window=win_name,
            )

        if win_name == "duplicate_reply":
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={"copies": 2, "batch_tick_id": int(normal_reply.batch_tick_id)},
            )
            self._last_clean_reply = normal_reply
            return DispatchPlan(
                replies_to_send=(normal_reply, normal_reply),
                is_faulted=True,
                fault_window=win_name,
            )

        if win_name == "stale_tick":
            if (
                self._last_clean_reply is not None
                and self._last_clean_reply.batch_tick_id < normal_reply.batch_tick_id
            ):
                stale_batch = self._last_clean_reply
                source = "cached_earlier_reply"
            else:
                stale_actions = tuple(
                    dataclasses.replace(a, tick_id=max(0, a.tick_id - 1))
                    for a in normal_reply.actions
                )
                stale_batch = dataclasses.replace(
                    normal_reply,
                    batch_tick_id=max(0, normal_reply.batch_tick_id - 1),
                    actions=stale_actions,
                )
                source = "decremented_tick"
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={
                    "source": source,
                    "stale_batch_tick_id": int(stale_batch.batch_tick_id),
                    "current_batch_tick_id": int(normal_reply.batch_tick_id),
                },
            )
            return DispatchPlan(
                replies_to_send=(stale_batch,),
                is_faulted=True,
                fault_window=win_name,
            )

        if win_name == "reorder_n_after_n1":
            # Hold real reply N; do NOT send now. On next batch N+1, send N+1 first then held N.
            self._held_reorder_reply = (
                conn_id,
                normal_reply,
                slot_off,
                float(normal_reply.batch_tick_id),
            )
            return DispatchPlan(
                replies_to_send=(),
                is_faulted=True,
                fault_window=win_name,
            )

        if win_name == "previous_session":
            prior_map: dict[int, int] = {}
            for a in normal_reply.actions:
                aid = int(a.agent_id)
                cur_sid = int(a.session_id)
                candidates = [s for s in self._prior_sessions.get(aid, ()) if s != cur_sid]
                if candidates:
                    prior_map[aid] = candidates[-1]
            if len(prior_map) != len(normal_reply.actions):
                self._record_fault(
                    window_index=win_idx,
                    window_name=win_name,
                    slot_offset_sec=slot_off,
                    outcome="skipped_no_real_prior_session",
                    conn_id=conn_id,
                    tick_batch=tick_batch,
                    detail={
                        "agents_with_real_prior_session": sorted(prior_map),
                        "required_agents": [int(a.agent_id) for a in normal_reply.actions],
                    },
                )
                return None
            prev_actions = tuple(
                dataclasses.replace(a, session_id=prior_map[int(a.agent_id)])
                for a in normal_reply.actions
            )
            prev_batch = dataclasses.replace(normal_reply, actions=prev_actions)
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={"injected_prior_sessions": {str(k): v for k, v in prior_map.items()}},
            )
            return DispatchPlan(
                replies_to_send=(prev_batch,),
                is_faulted=True,
                fault_window=win_name,
            )

        if win_name == "stale_epoch":
            stale_epochs: dict[int, tuple[int, str]] = {}
            for a in normal_reply.actions:
                aid = int(a.agent_id)
                sid = int(a.session_id)
                cur_ep = int(a.control_epoch)
                observed = [e for e in self._prior_epochs.get((aid, sid), ()) if e < cur_ep]
                if observed:
                    stale_epochs[aid] = (observed[-1], "observed_prior")
                elif cur_ep > 0:
                    stale_epochs[aid] = (cur_ep - 1, "decremented")
            if len(stale_epochs) != len(normal_reply.actions):
                self._record_fault(
                    window_index=win_idx,
                    window_name=win_name,
                    slot_offset_sec=slot_off,
                    outcome="skipped_epoch_zero",
                    conn_id=conn_id,
                    tick_batch=tick_batch,
                    detail={},
                )
                return None
            stale_actions = tuple(
                dataclasses.replace(a, control_epoch=stale_epochs[int(a.agent_id)][0])
                for a in normal_reply.actions
            )
            stale_batch = dataclasses.replace(normal_reply, actions=stale_actions)
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={
                    "injected_epochs": {
                        str(k): {"epoch": v[0], "source": v[1]} for k, v in stale_epochs.items()
                    }
                },
            )
            return DispatchPlan(
                replies_to_send=(stale_batch,),
                is_faulted=True,
                fault_window=win_name,
            )

        if win_name == "close_connection":
            self._require_new_conn_after_id = conn_id
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={"closing_conn_id": conn_id},
            )
            return DispatchPlan(
                replies_to_send=(),
                close_connection=True,
                is_faulted=True,
                dropped_or_withheld=True,
                fault_window=win_name,
            )

        if win_name == "withhold_2200ms":
            self._withhold_until = now + self.config.withhold_sec
            self._require_new_conn_after_id = conn_id
            self._record_fault(
                window_index=win_idx,
                window_name=win_name,
                slot_offset_sec=slot_off,
                outcome="injected",
                conn_id=conn_id,
                tick_batch=tick_batch,
                detail={"withhold_sec": self.config.withhold_sec},
            )
            return DispatchPlan(
                replies_to_send=(),
                is_faulted=True,
                dropped_or_withheld=True,
                fault_window=win_name,
            )

        return None

    def window_summary(self) -> dict[str, dict[str, int]]:
        return {k: dict(v) for k, v in self._window_stats.items()}


async def _read_frame_async(reader: asyncio.StreamReader) -> bytes | None:
    try:
        header = await reader.readexactly(_FRAME_HEADER.size)
    except asyncio.IncompleteReadError as exc:
        if not exc.partial:
            return None
        raise EOFError(f"Truncated IPC frame header: {len(exc.partial)} bytes") from exc
    (length,) = _FRAME_HEADER.unpack(header)
    if length > MAX_IPC_FRAME_BYTES:
        raise ValueError(
            f"IPC frame length {length} exceeds MAX_IPC_FRAME_BYTES ({MAX_IPC_FRAME_BYTES})"
        )
    if length == 0:
        return b""
    try:
        return await reader.readexactly(length)
    except asyncio.IncompleteReadError as exc:
        raise EOFError(
            f"Truncated IPC frame body: expected {length} bytes, got {len(exc.partial)}"
        ) from exc


def _has_queued_bytes(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> bool:
    """Return True if unread bytes are already buffered in `reader` or readable on the socket."""
    buf = getattr(reader, "_buffer", None)
    if buf:
        return True
    sock = writer.get_extra_info("socket")
    if sock is None:
        return False
    try:
        readable, _, _ = select.select([sock], [], [], 0.0)
        return bool(readable)
    except (OSError, ValueError):
        return False


class FaultTestPolicyServer:
    """Strictly loopback-only async TCP scheduled fault-injection test server."""

    def __init__(
        self,
        *,
        host: str = "127.0.0.1",
        port: int = 7777,
        schedule_config: FaultScheduleConfig | None = None,
        policy: DeterministicTestPolicy | None = None,
        prior_sessions_by_agent: dict[int, Sequence[int]] | None = None,
        fault_log_path: Path | str | None = None,
        timing_log_path: Path | str | None = None,
        summary_json_path: Path | str | None = None,
        clock: Callable[[], float] = time.monotonic,
        sleep_fn: Callable[[float], Awaitable[None]] = asyncio.sleep,
    ) -> None:
        if host not in _LOOPBACK_HOSTS:
            raise ValueError(
                f"FaultTestPolicyServer is strictly loopback-only; refusing bind host {host!r}"
            )
        self.host = host
        self.port = port
        self.policy = policy or DeterministicTestPolicy()
        self.controller = FaultScheduleController(
            schedule_config,
            clock=clock,
            prior_sessions_by_agent=prior_sessions_by_agent,
            fault_log_path=fault_log_path,
        )
        self.timings = SplitTimingTracker()
        self._sleep_fn = sleep_fn
        self._timing_log_path = Path(timing_log_path) if timing_log_path is not None else None
        self._timing_log_fh: IO[str] | None = None
        self._summary_json_path = Path(summary_json_path) if summary_json_path is not None else None
        self._server: asyncio.AbstractServer | None = None
        self._bound_port: int | None = None
        self._client_writers: set[asyncio.StreamWriter] = set()
        self._next_conn_id = 1
        self.connections_accepted = 0
        self._started_unix_ms = int(time.time() * 1000)

    @property
    def bound_port(self) -> int:
        if self._bound_port is None:
            raise RuntimeError("FaultTestPolicyServer is not started")
        return self._bound_port

    def _write_timing_record(self, entry: dict[str, Any]) -> None:
        if self._timing_log_path is None:
            return
        if self._timing_log_fh is None:
            self._timing_log_path.parent.mkdir(parents=True, exist_ok=True)
            self._timing_log_fh = self._timing_log_path.open("a", encoding="utf-8", buffering=1)
        self._timing_log_fh.write(json.dumps(entry, sort_keys=True) + "\n")

    def _close_timing_log(self) -> None:
        if self._timing_log_fh is not None:
            with contextlib.suppress(OSError):
                self._timing_log_fh.close()
            self._timing_log_fh = None

    async def start(self) -> None:
        self._started_unix_ms = int(time.time() * 1000)
        self._server = await asyncio.start_server(self._handle_client, self.host, self.port)
        assert self._server.sockets
        self._bound_port = int(self._server.sockets[0].getsockname()[1])
        LOGGER.info("FaultTestPolicyServer listening on %s:%d", self.host, self._bound_port)

    async def serve_forever(self) -> None:
        if self._server is None:
            await self.start()
        assert self._server is not None
        try:
            async with self._server:
                await self._server.serve_forever()
        finally:
            self._server = None
            self._close_timing_log()
            self.write_summary()

    async def stop(self) -> None:
        if self._server is not None:
            self._server.close()
            for writer in list(self._client_writers):
                writer.close()
            await self._server.wait_closed()
            self._server = None
        self._close_timing_log()
        self.write_summary()

    def build_summary(self) -> dict[str, Any]:
        return {
            "tool": "eq_agent_trainer.fault_test_policy",
            "host": self.host,
            "port": self._bound_port if self._bound_port is not None else self.port,
            "clock_source": "time.perf_counter_ns + time.monotonic",
            "started_unix_ms": self._started_unix_ms,
            "schedule_armed": self.controller.is_armed,
            "elapsed_sec": round(self.controller.elapsed_sec, 3),
            "connections_accepted": self.connections_accepted,
            "reconnects": max(0, self.connections_accepted - 1),
            **self.timings.summary(),
            "fault_windows": self.controller.window_summary(),
            "fault_event_count": len(self.controller.fault_events),
        }

    def write_summary(self) -> Path | None:
        if self._summary_json_path is None:
            return None
        self._summary_json_path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self._summary_json_path.with_name(
            f".{self._summary_json_path.name}.{os.getpid()}.tmp"
        )
        payload = json.dumps(self.build_summary(), indent=2, sort_keys=True) + "\n"
        try:
            tmp.write_text(payload, encoding="utf-8")
            os.replace(tmp, self._summary_json_path)
        finally:
            if tmp.exists():
                tmp.unlink(missing_ok=True)
        return self._summary_json_path

    async def _handle_client(
        self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter
    ) -> None:
        sock = writer.get_extra_info("socket")
        if sock is not None:
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

        conn_id = self._next_conn_id
        self._next_conn_id += 1
        self.connections_accepted += 1
        self._client_writers.add(writer)
        self.controller.on_new_connection(conn_id)
        draining_after_delay: str | None = None

        try:
            while True:
                queued_behind: str | None = None
                if draining_after_delay is not None:
                    # Yield once so completed IOCP/selector reads from the delay land in reader.
                    await asyncio.sleep(0)
                    if _has_queued_bytes(reader, writer):
                        queued_behind = draining_after_delay
                    else:
                        draining_after_delay = None

                payload = await _read_frame_async(reader)
                if payload is None:
                    break

                recv_unix_ms = int(time.time() * 1000)
                t0 = time.perf_counter_ns()
                tick_batch = TickBatch.from_wire(decode_msgpack(payload))
                t1 = time.perf_counter_ns()

                batch_size = len(tick_batch.steps)
                self.timings.record_batch_size(batch_size)
                lowest_session_id = (
                    int(min(tick_batch.steps, key=lambda s: int(s.agent_id)).session_id)
                    if tick_batch.steps
                    else None
                )

                encourage = self.controller.should_encourage_movement()
                normal_reply, any_moving = self.policy.decide_batch(
                    tick_batch, encourage_movement=encourage
                )
                t2 = time.perf_counter_ns()

                plan = self.controller.plan_dispatch(
                    conn_id, tick_batch, normal_reply, any_moving=any_moving
                )

                if plan.is_faulted:
                    self.timings.faulted_batches += 1
                elif queued_behind is not None:
                    self.timings.queued_behind_delay_batches += 1
                if plan.dropped_or_withheld:
                    self.timings.dropped_or_withheld_batches += 1

                if plan.delay_ms > 0.0:
                    await self._sleep_fn(plan.delay_ms / 1000.0)
                    draining_after_delay = plan.fault_window or "delay"

                encode_ms: float | None = None
                socket_write_ms: float | None = None
                if plan.replies_to_send:
                    t3 = time.perf_counter_ns()
                    frames = [
                        pack_length_prefixed(encode_msgpack(rep)) for rep in plan.replies_to_send
                    ]
                    t4 = time.perf_counter_ns()
                    for frame in frames:
                        writer.write(frame)
                    await writer.drain()
                    t_done = time.perf_counter_ns()
                    encode_ms = (t4 - t3) / 1e6
                    socket_write_ms = (t_done - t4) / 1e6
                else:
                    t_done = time.perf_counter_ns()

                decode_ms = (t1 - t0) / 1e6
                policy_ms = (t2 - t1) / 1e6
                server_total_ms = (t_done - t0) / 1e6
                is_clean = not plan.is_faulted and queued_behind is None

                if is_clean and encode_ms is not None and socket_write_ms is not None:
                    self.timings.record_clean_timing(
                        batch_size,
                        decode_ms=decode_ms,
                        policy_ms=policy_ms,
                        encode_ms=encode_ms,
                        socket_write_ms=socket_write_ms,
                        server_total_ms=server_total_ms,
                    )

                self._write_timing_record(
                    {
                        "conn_id": conn_id,
                        "batch_tick_id": int(tick_batch.batch_tick_id),
                        "session_id": lowest_session_id,
                        "batch_size": batch_size,
                        "fault_window": plan.fault_window,
                        "queued_behind_delay": queued_behind,
                        "clean": is_clean,
                        "answered": bool(plan.replies_to_send),
                        "recv_unix_ms": recv_unix_ms,
                        "recv_mono_ms": round(t0 / 1e6, 3),
                        "decode_ms": round(decode_ms, 6),
                        "policy_ms": round(policy_ms, 6),
                        "encode_ms": round(encode_ms, 6) if encode_ms is not None else None,
                        "socket_write_ms": (
                            round(socket_write_ms, 6) if socket_write_ms is not None else None
                        ),
                        "server_total_ms": round(server_total_ms, 6),
                    }
                )

                if plan.close_connection:
                    break
        except (
            ValueError,
            TypeError,
            KeyError,
            EOFError,
            msgpack.ExtraData,
            msgpack.UnpackException,
        ) as exc:
            LOGGER.warning("Closing test connection %d due to protocol error: %s", conn_id, exc)
        except ConnectionError as exc:
            LOGGER.info("Test connection %d closed by peer: %s", conn_id, exc)
        finally:
            self._client_writers.discard(writer)
            writer.close()
            with contextlib.suppress(OSError):
                await writer.wait_closed()


def build_arg_parser() -> argparse.ArgumentParser:
    """Create CLI argument parser for `python -m eq_agent_trainer.fault_test_policy`."""
    parser = argparse.ArgumentParser(
        description=(
            "Loopback-only deterministic scheduled fault-injection test policy server "
            "(standalone test tool only, never the default trainer server)."
        )
    )
    parser.add_argument(
        "--host", default="127.0.0.1", help="Loopback host only (127.0.0.1, ::1, or localhost)."
    )
    parser.add_argument("--port", type=int, default=7777, help="TCP port (default 7777).")
    parser.add_argument(
        "--baseline-sec", type=float, default=300.0, help="Clean normal baseline duration (s)."
    )
    parser.add_argument(
        "--window-sec", type=float, default=60.0, help="Duration of each fault window (s)."
    )
    parser.add_argument(
        "--inject-offsets",
        default="10,25,40",
        help="Comma-separated offsets (s) inside each fault window (default 10,25,40).",
    )
    parser.add_argument(
        "--min-batch-size",
        type=int,
        default=6,
        help="Minimum batch size to start the schedule and accept fault injections (default 6).",
    )
    parser.add_argument(
        "--prior-eqtraj",
        action="append",
        default=[],
        help="Prior .eqtraj file (e.g. Part A recording) supplying real prior session_ids.",
    )
    parser.add_argument(
        "--await-session-relaunch",
        action="store_true",
        help=(
            "Warmup/relaunch mode: record only numeric session_ids from an initial pass and "
            "do not start the timed schedule until a full relaunched batch arrives with every "
            "slot's session_id differing from its earlier value."
        ),
    )
    parser.add_argument(
        "--fault-log",
        default=None,
        help="Path to structured JSONL fault log (tick, epoch, session, fault kind, outcome).",
    )
    parser.add_argument(
        "--timing-log",
        default=None,
        help=(
            "Optional JSONL per-request timing log (one line per batch, including faulted and "
            "unanswered batches; conn_id, batch_tick_id, lowest-slot session_id, durations)."
        ),
    )
    parser.add_argument(
        "--summary-json",
        default=None,
        help="Path to write split p50/p95/p99 timing & fault summary JSON on shutdown.",
    )
    return parser


def main(argv: list[str] | None = None) -> None:
    """Run the loopback-only scheduled fault-injection test policy server."""
    logging.basicConfig(
        level=logging.INFO, format="%(asctime)s %(levelname)s %(name)s: %(message)s"
    )
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    if args.await_session_relaunch and args.prior_eqtraj:
        parser.error("--await-session-relaunch cannot be combined with --prior-eqtraj")
    offsets = tuple(float(tok.strip()) for tok in args.inject_offsets.split(",") if tok.strip())
    cfg = FaultScheduleConfig(
        baseline_sec=args.baseline_sec,
        window_sec=args.window_sec,
        inject_offsets_sec=offsets,
        min_batch_size=args.min_batch_size,
        await_session_relaunch=args.await_session_relaunch,
    )
    prior_sessions = (
        load_prior_sessions_from_eqtraj(args.prior_eqtraj) if args.prior_eqtraj else None
    )
    server = FaultTestPolicyServer(
        host=args.host,
        port=args.port,
        schedule_config=cfg,
        prior_sessions_by_agent=prior_sessions,
        fault_log_path=args.fault_log,
        timing_log_path=args.timing_log,
        summary_json_path=args.summary_json,
    )
    with contextlib.suppress(KeyboardInterrupt):
        asyncio.run(server.serve_forever())
    print(json.dumps(server.build_summary(), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
