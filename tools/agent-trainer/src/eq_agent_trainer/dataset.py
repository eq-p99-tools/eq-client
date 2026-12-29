"""`.eqtraj` trajectory reader, writer, and episode-level dataset utilities."""

from __future__ import annotations

import argparse
import io
import json
import logging
import math
import os
import random
import struct
from collections import defaultdict
from collections.abc import Iterable, Iterator, Sequence
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, BinaryIO

import msgpack
import zstandard as zstd

from eq_agent_trainer.constants import (
    COMPAT_OBSERVATION_REVISIONS,
    EQTRAJ_MAGIC,
    MAX_IPC_FRAME_BYTES,
    SOLO_COMPAT_OBSERVATION_REVISION,
)
from eq_agent_trainer.contract import (
    TrajectoryFileHeader,
    TrajectoryFrame,
    decode_msgpack,
    encode_msgpack,
    pack_length_prefixed,
    read_exact,
    read_length_prefixed,
)

LOGGER = logging.getLogger(__name__)
EpisodeKey = tuple[int, int, int]  # (agent_id, session_id, episode_id)
SessionKey = tuple[int, int]  # (agent_id, session_id)
RECORDING_REPORT_SUFFIX = ".report.json"
RECORDING_EXCLUDE_SUFFIX = ".exclude.json"
RECORDING_EXCLUDE_VERSION = 1
_FRAME_HEADER = struct.Struct(">I")
_ZSTD_READ_CHUNK_BYTES = 65_536
_NOMINAL_TICK_SEC = 0.1
_MAX_CONTIGUOUS_TICK_MS = 5_000
_STILL_SPEED_EPS = 0.05
_STILL_POS_DELTA_EPS = 0.05
_JUMP_EVENT_KINDS: frozenset[str] = frozenset({"ZoneChanged", "SelfRespawned", "SelfDied"})
_SELF_VEL_JUMP_DIST = 25.0


@dataclass(frozen=True, slots=True)
class RecordingReport:
    """Atomic writer close-out sidecar (`<recording>.report.json`) for a `.eqtraj` file."""

    frames: int
    bytes: int
    lost: int
    error: str | None = None
    # None means unmarked; a writer has to state the revision itself.
    observation_revision: int | None = None
    # Revision 5+ sidecar flag: whether any group chat lines were spoken during the recording.
    group_lines_spoken: bool | None = None

    def to_dict(self) -> dict[str, int | bool | str | None]:
        out: dict[str, int | bool | str | None] = {
            "frames": int(self.frames),
            "bytes": int(self.bytes),
            "lost": int(self.lost),
            "error": self.error,
        }
        if self.observation_revision is not None:
            out["observation_revision"] = int(self.observation_revision)
        if self.group_lines_spoken is not None:
            out["group_lines_spoken"] = bool(self.group_lines_spoken)
        return out

    @classmethod
    def from_dict(cls, raw: object) -> RecordingReport:
        if not isinstance(raw, dict):
            raise ValueError("RecordingReport JSON must be an object")
        parsed: dict[str, int] = {}
        for field_name in ("frames", "bytes", "lost"):
            if field_name not in raw:
                raise ValueError(f"RecordingReport missing required field {field_name!r}")
            val = raw[field_name]
            if isinstance(val, bool) or not isinstance(val, int) or val < 0:
                raise ValueError(
                    f"RecordingReport field {field_name!r} must be a non-negative integer"
                )
            parsed[field_name] = val
        if "error" not in raw:
            raise ValueError("RecordingReport missing required field 'error'")
        err = raw["error"]
        if err is not None and not isinstance(err, str):
            raise ValueError("RecordingReport field 'error' must be null or a string")
        obs_rev: int | None = None
        if "observation_revision" in raw:
            rev_val = raw["observation_revision"]
            if isinstance(rev_val, bool) or not isinstance(rev_val, int) or rev_val < 0:
                raise ValueError(
                    "RecordingReport field 'observation_revision' must be a non-negative integer"
                )
            obs_rev = rev_val
        group_lines_spoken: bool | None = None
        if "group_lines_spoken" in raw:
            spoken_val = raw["group_lines_spoken"]
            if not isinstance(spoken_val, bool):
                raise ValueError("RecordingReport field 'group_lines_spoken' must be a boolean")
            group_lines_spoken = spoken_val
        return cls(
            frames=parsed["frames"],
            bytes=parsed["bytes"],
            lost=parsed["lost"],
            error=err,
            observation_revision=obs_rev,
            group_lines_spoken=group_lines_spoken,
        )


def recording_has_group(frames: Sequence[TrajectoryFrame]) -> bool:
    """Return True if any frame has group roster entries, group roles, or group goals."""
    for frame in frames:
        obs = frame.obs
        if obs.group:
            return True
        if obs.goal.kind in ("AssistMember", "FollowMember"):
            return True
        if obs.goal.role in ("MainTank", "MeleeDps"):
            return True
        if obs.target is not None and obs.target.is_group_member:
            return True
        if any(actor.is_group_member for actor in obs.nearby):
            return True
    return False


def validate_recording_observation_revision(
    integrity: RecordingIntegrityCheck,
    *,
    frames: Sequence[TrajectoryFrame] | None = None,
    mask_stuck: bool = True,
    source: str = "",
    purpose: str = "training",
) -> None:
    """Validate that a recording's `observation_revision` is eligible for training or evaluation.

    Accepts revisions in `COMPAT_OBSERVATION_REVISIONS` (revisions 4 and 5) unconditionally,
    and accepts `SOLO_COMPAT_OBSERVATION_REVISION` (revision 3) only for solo recordings
    without any group observations when `mask_stuck=True` blanks the differing `stuck` flag.
    Raises `ValueError` with a specific reason when the companion `.report.json` is
    missing/unreadable, omits `observation_revision`, carries a group in revision 3, or
    carries any other revision.
    """
    label = f" {source!r}" if source else ""
    accepted_revs = ", ".join(str(r) for r in sorted(COMPAT_OBSERVATION_REVISIONS))
    if integrity.report is None:
        detail = integrity.reason or "missing report sidecar"
        raise ValueError(
            f"Refusing recording{label} for {purpose}: {detail} "
            f"(cannot verify observation_revision in {{{accepted_revs}}})"
        )
    rev = integrity.report.observation_revision
    if rev is None:
        raise ValueError(
            f"Refusing recording{label} for {purpose}: report sidecar is missing required "
            f"'observation_revision' field (requires one of {{{accepted_revs}}})"
        )
    if rev in COMPAT_OBSERVATION_REVISIONS:
        return
    if rev == SOLO_COMPAT_OBSERVATION_REVISION:
        if not mask_stuck:
            raise ValueError(
                f"Refusing recording{label} for {purpose}: observation_revision={rev} requires "
                "featurizer_config.mask_stuck=True so stuck inputs match revisions "
                f"{{{accepted_revs}}}"
            )
        if frames is None:
            raise ValueError(
                f"Refusing recording{label} for {purpose}: observation_revision={rev} is "
                "accepted only for solo recordings without a group (frames required to verify)"
            )
        if recording_has_group(frames):
            raise ValueError(
                f"Refusing recording{label} for {purpose}: observation_revision={rev} contains "
                f"group observations; revision {SOLO_COMPAT_OBSERVATION_REVISION} is accepted "
                "only for solo recordings without a group (group recordings require "
                f"observation_revision in {{{accepted_revs}}})"
            )
        return
    raise ValueError(
        f"Refusing recording{label} for {purpose}: observation_revision={rev} "
        f"but this trainer understands only revisions {{{accepted_revs}}} "
        f"(or solo-only {SOLO_COMPAT_OBSERVATION_REVISION})"
    )


@dataclass(frozen=True, slots=True)
class RecordingIntegrityCheck:
    """Outcome of verifying a `.eqtraj` read result against its `.report.json` sidecar."""

    clean: bool
    report: RecordingReport | None
    actual_bytes: int
    parsed_frames: int
    reason: str | None = None


@dataclass(frozen=True, slots=True)
class RecordingVelocitySanity:
    """Summary of observed NPC and self velocities across a trajectory recording."""

    frames_checked: int
    npc_observations: int
    nonzero_npc_vel_observations: int
    self_observations: int
    nonzero_self_vel_observations: int
    warnings: tuple[str, ...]


def _is_nonzero_vel(vel: tuple[float, float, float]) -> bool:
    """Return True if at least one finite velocity component is non-zero."""
    return any(math.isfinite(c) and c != 0.0 for c in vel)


def check_recording_velocity_sanity(
    frames: Sequence[TrajectoryFrame],
    *,
    source: str = "",
) -> RecordingVelocitySanity:
    """Check whether a recording contains only zero velocities for NPCs or self.

    Counts each unique NPC `(spawn_id, revision)` at most once per frame across
    `obs.nearby` and `obs.target`. Non-finite components (`NaN`/`inf`) do not
    count as valid non-zero speeds.
    """
    npc_obs = 0
    nonzero_npc = 0
    self_obs = 0
    nonzero_self = 0

    for frame in frames:
        obs = frame.obs
        self_obs += 1
        if _is_nonzero_vel(obs.self_state.vel):
            nonzero_self += 1

        seen_npcs: set[tuple[int, int]] = set()
        actors = (*obs.nearby, obs.target) if obs.target is not None else obs.nearby
        for actor in actors:
            if actor.kind != "Npc":
                continue
            akey = (actor.spawn_id, actor.revision)
            if akey in seen_npcs:
                continue
            seen_npcs.add(akey)
            npc_obs += 1
            if _is_nonzero_vel(actor.vel):
                nonzero_npc += 1

    label = f" in {source}" if source else ""
    warnings: list[str] = []
    if npc_obs > 0 and nonzero_npc == 0:
        warnings.append(
            f"All {npc_obs} NPC observations across {len(frames)} frames{label} "
            "have zero velocity; NPC speed may not be populated"
        )
    if self_obs > 0 and nonzero_self == 0:
        warnings.append(
            f"All {self_obs} self observations across {len(frames)} frames{label} "
            "have zero velocity; self speed may not be populated"
        )

    return RecordingVelocitySanity(
        frames_checked=len(frames),
        npc_observations=npc_obs,
        nonzero_npc_vel_observations=nonzero_npc,
        self_observations=self_obs,
        nonzero_self_vel_observations=nonzero_self,
        warnings=tuple(warnings),
    )


def recording_report_path(eqtraj_path: Path | str) -> Path:
    """Return the companion sidecar path (`<path>.report.json`) for a `.eqtraj` file."""
    path = Path(eqtraj_path)
    return path.with_name(path.name + RECORDING_REPORT_SUFFIX)


def write_recording_report(eqtraj_path: Path | str, report: RecordingReport) -> Path:
    """Atomically write `<path>.report.json` via a temp file and rename."""
    report_path = recording_report_path(eqtraj_path)
    tmp_path = report_path.with_name(f".{report_path.name}.{os.getpid()}.tmp")
    payload = json.dumps(report.to_dict(), indent=2, sort_keys=True) + "\n"
    try:
        tmp_path.write_text(payload, encoding="utf-8")
        os.replace(tmp_path, report_path)
    finally:
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)
    return report_path


def read_recording_report(eqtraj_path: Path | str) -> RecordingReport | None:
    """Read `<path>.report.json` if present; return `None` when missing."""
    report_path = recording_report_path(eqtraj_path)
    if not report_path.is_file():
        return None
    raw = json.loads(report_path.read_text(encoding="utf-8"))
    return RecordingReport.from_dict(raw)


_EXCLUSION_ALLOWED_KEYS: frozenset[str] = frozenset(
    {"slot", "episode_id", "from_frame", "to_frame", "from_tick", "to_tick", "reason"}
)
_EXCLUSIONS_TOP_KEYS: frozenset[str] = frozenset({"version", "exclusions"})


def _parse_optional_nonneg_int(raw: dict[str, Any], field: str, ctx: str) -> int | None:
    val = raw.get(field)
    if val is None:
        return None
    if isinstance(val, bool) or not isinstance(val, int) or val < 0:
        raise ValueError(f"{ctx} field {field!r} must be null or a non-negative integer")
    return val


@dataclass(frozen=True, slots=True)
class RecordingExclusion:
    """One excluded slot or frame/tick range in `<recording>.exclude.json`.

    Bounds are inclusive on both ends; `None` means unbounded on that side.
    Leaving all four of `from_frame`, `to_frame`, `from_tick`, `to_tick` as `None`
    excludes the entire slot (or the entire `episode_id` of that slot when set).
    """

    slot: int
    reason: str
    from_frame: int | None = None
    to_frame: int | None = None
    from_tick: int | None = None
    to_tick: int | None = None
    episode_id: int | None = None

    def __post_init__(self) -> None:
        if isinstance(self.slot, bool) or not isinstance(self.slot, int) or self.slot < 0:
            raise ValueError("RecordingExclusion field 'slot' must be a non-negative integer")
        if not isinstance(self.reason, str) or not self.reason.strip():
            raise ValueError("RecordingExclusion field 'reason' must be a non-empty string")
        for name in ("from_frame", "to_frame", "from_tick", "to_tick", "episode_id"):
            val = getattr(self, name)
            if val is not None and (isinstance(val, bool) or not isinstance(val, int) or val < 0):
                raise ValueError(
                    f"RecordingExclusion field {name!r} must be null or a non-negative integer"
                )
        if (
            self.from_frame is not None
            and self.to_frame is not None
            and self.from_frame > self.to_frame
        ):
            raise ValueError(
                f"RecordingExclusion has from_frame ({self.from_frame}) > "
                f"to_frame ({self.to_frame})"
            )
        if (
            self.from_tick is not None
            and self.to_tick is not None
            and self.from_tick > self.to_tick
        ):
            raise ValueError(
                f"RecordingExclusion has from_tick ({self.from_tick}) > to_tick ({self.to_tick})"
            )

    def to_dict(self) -> dict[str, int | str | None]:
        out: dict[str, int | str | None] = {
            "slot": int(self.slot),
            "from_frame": None if self.from_frame is None else int(self.from_frame),
            "to_frame": None if self.to_frame is None else int(self.to_frame),
            "from_tick": None if self.from_tick is None else int(self.from_tick),
            "to_tick": None if self.to_tick is None else int(self.to_tick),
            "reason": self.reason,
        }
        if self.episode_id is not None:
            out["episode_id"] = int(self.episode_id)
        return out

    @classmethod
    def from_dict(cls, raw: object) -> RecordingExclusion:
        if not isinstance(raw, dict):
            raise ValueError("RecordingExclusion entry must be a JSON object")
        unknown = sorted(set(raw.keys()) - _EXCLUSION_ALLOWED_KEYS)
        if unknown:
            raise ValueError(f"RecordingExclusion has unknown field(s): {unknown}")
        if "slot" not in raw:
            raise ValueError("RecordingExclusion missing required field 'slot'")
        slot = raw["slot"]
        if isinstance(slot, bool) or not isinstance(slot, int) or slot < 0:
            raise ValueError("RecordingExclusion field 'slot' must be a non-negative integer")
        if "reason" not in raw:
            raise ValueError("RecordingExclusion missing required field 'reason'")
        reason = raw["reason"]
        if not isinstance(reason, str) or not reason.strip():
            raise ValueError("RecordingExclusion field 'reason' must be a non-empty string")
        return cls(
            slot=slot,
            reason=reason,
            from_frame=_parse_optional_nonneg_int(raw, "from_frame", "RecordingExclusion"),
            to_frame=_parse_optional_nonneg_int(raw, "to_frame", "RecordingExclusion"),
            from_tick=_parse_optional_nonneg_int(raw, "from_tick", "RecordingExclusion"),
            to_tick=_parse_optional_nonneg_int(raw, "to_tick", "RecordingExclusion"),
            episode_id=_parse_optional_nonneg_int(raw, "episode_id", "RecordingExclusion"),
        )


@dataclass(frozen=True, slots=True)
class RecordingExclusions:
    """Companion exclusion list sidecar (`<recording>.exclude.json`) for a `.eqtraj` file."""

    exclusions: tuple[RecordingExclusion, ...] = ()
    version: int = RECORDING_EXCLUDE_VERSION

    def __post_init__(self) -> None:
        if (
            isinstance(self.version, bool)
            or not isinstance(self.version, int)
            or self.version != RECORDING_EXCLUDE_VERSION
        ):
            raise ValueError(
                f"Unsupported RecordingExclusions version={self.version!r} "
                f"(expected {RECORDING_EXCLUDE_VERSION})"
            )

    def to_dict(self) -> dict[str, Any]:
        return {
            "version": int(self.version),
            "exclusions": [e.to_dict() for e in self.exclusions],
        }

    @classmethod
    def from_dict(cls, raw: object) -> RecordingExclusions:
        if not isinstance(raw, dict):
            raise ValueError("RecordingExclusions JSON must be an object")
        unknown = sorted(set(raw.keys()) - _EXCLUSIONS_TOP_KEYS)
        if unknown:
            raise ValueError(f"RecordingExclusions has unknown field(s): {unknown}")
        if "version" not in raw:
            raise ValueError("RecordingExclusions missing required field 'version'")
        ver = raw["version"]
        if isinstance(ver, bool) or not isinstance(ver, int) or ver != RECORDING_EXCLUDE_VERSION:
            raise ValueError(
                f"Unsupported RecordingExclusions version={ver!r} "
                f"(expected {RECORDING_EXCLUDE_VERSION})"
            )
        if "exclusions" not in raw or not isinstance(raw["exclusions"], list):
            raise ValueError("RecordingExclusions field 'exclusions' must be a list")
        entries = tuple(RecordingExclusion.from_dict(item) for item in raw["exclusions"])
        return cls(exclusions=entries, version=ver)


def recording_exclude_path(eqtraj_path: Path | str) -> Path:
    """Return the companion exclusion sidecar path (`<path>.exclude.json`) for a `.eqtraj` file."""
    path = Path(eqtraj_path)
    return path.with_name(path.name + RECORDING_EXCLUDE_SUFFIX)


def write_recording_exclusions(
    eqtraj_path: Path | str,
    exclusions: RecordingExclusions,
) -> Path:
    """Atomically write `<path>.exclude.json` via a temp file and rename."""
    excl_path = recording_exclude_path(eqtraj_path)
    tmp_path = excl_path.with_name(f".{excl_path.name}.{os.getpid()}.tmp")
    payload = json.dumps(exclusions.to_dict(), indent=2) + "\n"
    try:
        tmp_path.write_text(payload, encoding="utf-8")
        os.replace(tmp_path, excl_path)
    finally:
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)
    return excl_path


def read_recording_exclusions(eqtraj_path: Path | str) -> RecordingExclusions | None:
    """Read and validate `<path>.exclude.json` if present; return `None` when missing."""
    excl_path = recording_exclude_path(eqtraj_path)
    if not excl_path.is_file():
        return None
    raw = json.loads(excl_path.read_text(encoding="utf-8"))
    return RecordingExclusions.from_dict(raw)


@dataclass(frozen=True, slots=True)
class EpisodeSegment:
    """Contiguous kept slice of one recorded episode, never joined across an exclusion gap.

    When a segment ends because later frames of the same episode were excluded
    (`cut_by_exclusion=True`), `truncated` is unconditionally `True` and `terminated`
    is unconditionally `False` (cut off, never finished).
    """

    key: EpisodeKey
    segment_index: int
    frames: tuple[TrajectoryFrame, ...]
    frame_indices: tuple[int, ...]
    truncated: bool
    terminated: bool
    cut_by_exclusion: bool
    started_after_cut: bool = False


@dataclass(frozen=True, slots=True)
class ExclusionApplyResult:
    """Outcome of applying optional `<recording>.exclude.json` rules to one file's frames."""

    segments: tuple[EpisodeSegment, ...]
    excluded_frame_count: int
    kept_frame_count: int
    excluded_by_rule: tuple[tuple[RecordingExclusion, int], ...]


def resolve_excluded_frame_indices(
    frames: Sequence[TrajectoryFrame],
    exclusions: RecordingExclusions,
    *,
    source: str = "",
) -> tuple[set[int], tuple[tuple[RecordingExclusion, int], ...]]:
    """Resolve exclusion rules against 0-based file frame indices and per-slot `tick_id`.

    When a rule supplies both frame bounds (`from_frame`/`to_frame`) and tick bounds
    (`from_tick`/`to_tick`), both must select the exact same frame set for that slot
    (catching file-index vs slot-tick mixups). Any rule matching zero frames raises
    `ValueError`.
    """
    label = f" in {source}" if source else ""
    excluded: set[int] = set()
    by_rule: list[tuple[RecordingExclusion, int]] = []

    for rule_idx, rule in enumerate(exclusions.exclusions):
        candidates = [
            (idx, frame)
            for idx, frame in enumerate(frames)
            if frame.agent_id == rule.slot
            and (rule.episode_id is None or frame.episode_id == rule.episode_id)
        ]
        has_frame = rule.from_frame is not None or rule.to_frame is not None
        has_tick = rule.from_tick is not None or rule.to_tick is not None

        if not candidates:
            raise ValueError(
                f"Exclusion #{rule_idx} references slot {rule.slot}"
                + (f" episode_id={rule.episode_id}" if rule.episode_id is not None else "")
                + f" which is not present{label}"
            )

        if has_tick and not has_frame and rule.episode_id is None:
            slot_episodes = sorted({frame.episode_id for _, frame in candidates})
            if len(slot_episodes) > 1:
                raise ValueError(
                    f"Exclusion #{rule_idx} for slot {rule.slot}{label} specifies tick bounds "
                    f"without 'episode_id' or frame bounds across {len(slot_episodes)} episodes "
                    f"({slot_episodes}); specify 'episode_id' or frame bounds"
                )

        if not has_frame and not has_tick:
            matched = {idx for idx, _ in candidates}
        else:
            frame_matched: set[int] | None = None
            tick_matched: set[int] | None = None
            if has_frame:
                frame_matched = {
                    idx
                    for idx, _ in candidates
                    if (rule.from_frame is None or idx >= rule.from_frame)
                    and (rule.to_frame is None or idx <= rule.to_frame)
                }
            if has_tick:
                tick_matched = {
                    idx
                    for idx, frame in candidates
                    if (rule.from_tick is None or frame.tick_id >= rule.from_tick)
                    and (rule.to_tick is None or frame.tick_id <= rule.to_tick)
                }
            if frame_matched is not None and tick_matched is not None:
                if frame_matched != tick_matched:
                    raise ValueError(
                        f"Exclusion #{rule_idx} for slot {rule.slot}{label} has mismatched "
                        f"frame bounds [{rule.from_frame}, {rule.to_frame}] "
                        f"({len(frame_matched)} frames) vs tick bounds "
                        f"[{rule.from_tick}, {rule.to_tick}] ({len(tick_matched)} frames)"
                    )
                matched = frame_matched
            else:
                matched = frame_matched if frame_matched is not None else (tick_matched or set())

        if not matched:
            raise ValueError(
                f"Exclusion #{rule_idx} for slot {rule.slot}{label} matched 0 frames "
                f"(from_frame={rule.from_frame}, to_frame={rule.to_frame}, "
                f"from_tick={rule.from_tick}, to_tick={rule.to_tick}, "
                f"episode_id={rule.episode_id})"
            )

        overlap = excluded & matched
        if overlap:
            raise ValueError(
                f"Exclusion #{rule_idx} for slot {rule.slot}{label} overlaps earlier "
                f"exclusion(s) on {len(overlap)} frame(s)"
            )

        excluded.update(matched)
        by_rule.append((rule, len(matched)))

    return excluded, tuple(by_rule)


def apply_recording_exclusions(
    frames: Sequence[TrajectoryFrame],
    exclusions: RecordingExclusions | None,
    *,
    source: str = "",
    require_contiguous_ticks: bool = True,
    dropped_episodes: set[EpisodeKey] | None = None,
) -> ExclusionApplyResult:
    """Apply exclusion rules to one file's frames and split episodes without joining across gaps.

    Exclusions are resolved against the original 0-based file frame indices before any
    `dropped_episodes` (e.g. incomplete tail recovery) are removed. Every episode split or cut
    short by an exclusion ends as `truncated=True, terminated=False` (`cut_by_exclusion=True`)
    and any frames kept after a middle cut begin a separate segment (`started_after_cut=True`).
    """
    excluded_indices: set[int] = set()
    by_rule: tuple[tuple[RecordingExclusion, int], ...] = ()
    if exclusions is not None and exclusions.exclusions:
        excluded_indices, by_rule = resolve_excluded_frame_indices(
            frames, exclusions, source=source
        )

    dropped_set = dropped_episodes or set()
    grouped: dict[EpisodeKey, list[tuple[int, TrajectoryFrame]]] = defaultdict(list)
    for file_idx, frame in enumerate(frames):
        key: EpisodeKey = (frame.agent_id, frame.session_id, frame.episode_id)
        if key in dropped_set:
            continue
        grouped[key].append((file_idx, frame))

    segments: list[EpisodeSegment] = []
    kept_total = 0

    for key in sorted(grouped.keys()):
        ep_items = grouped[key]
        ep_items.sort(key=lambda item: item[1].tick_id)
        # Reject duplicate tick_ids across the episode before cutting.
        validate_episode_continuity(key, [f for _, f in ep_items], allow_gaps=True)

        seg_idx = 0
        pos = 0
        n_ep = len(ep_items)
        while pos < n_ep:
            if ep_items[pos][0] in excluded_indices:
                pos += 1
                continue

            start_pos = pos
            run_frames: list[TrajectoryFrame] = []
            run_indices: list[int] = []
            while pos < n_ep and ep_items[pos][0] not in excluded_indices:
                run_indices.append(ep_items[pos][0])
                run_frames.append(ep_items[pos][1])
                pos += 1

            validate_episode_continuity(key, run_frames, allow_gaps=not require_contiguous_ticks)
            cut_at_end = pos < n_ep
            if cut_at_end:
                # Cut off by exclusion: always truncated, never finished/terminated.
                truncated = True
                terminated = False
            else:
                terminated = any(ev.kind == "SelfDied" for ev in run_frames[-1].obs.events)
                truncated = not terminated

            segments.append(
                EpisodeSegment(
                    key=key,
                    segment_index=seg_idx,
                    frames=tuple(run_frames),
                    frame_indices=tuple(run_indices),
                    truncated=truncated,
                    terminated=terminated,
                    cut_by_exclusion=cut_at_end,
                    started_after_cut=(start_pos > 0),
                )
            )
            kept_total += len(run_frames)
            seg_idx += 1

    return ExclusionApplyResult(
        segments=tuple(segments),
        excluded_frame_count=len(excluded_indices),
        kept_frame_count=kept_total,
        excluded_by_rule=by_rule,
    )


def _shared_file_clock_ms(segments: Sequence[EpisodeSegment]) -> dict[int, int]:
    """Map every frame index of one file to a clock that all its slots share.

    `obs.tick_ms` counts from each slot's own launch, and the host logs its slots in one after
    another, so equal `tick_ms` values of two slots can lie far apart. All slots write to one
    file in decision order, which makes the file position the common order. Each slot joins the
    clock where its first frame stands, and the clock never runs backward along the file.
    """
    ordered = sorted(
        (f_idx, seg.key[0], frame.obs.tick_ms)
        for seg in segments
        for f_idx, frame in zip(seg.frame_indices, seg.frames, strict=True)
    )
    clock = 0
    offsets: dict[int, int] = {}
    shared: dict[int, int] = {}
    for f_idx, agent_id, tick_ms in ordered:
        offset = offsets.setdefault(agent_id, clock - tick_ms)
        clock = max(clock, tick_ms + offset)
        shared[f_idx] = clock
    return shared


def split_segments_by_time_stretch(
    segments: Sequence[EpisodeSegment],
    *,
    stretch_ms: int,
) -> list[tuple[EpisodeSegment, int]]:
    """Slice one file's episode segments where its shared clock crosses a stretch boundary.

    All party members of the recording are cut at the same places in the file, so everything
    recorded during bucket `b` receives the same bucket id for train/val splitting. Any segment
    cut at a stretch boundary ends with `truncated=True, terminated=False` and the following
    slice sets `started_after_cut=True` so recurrent state resets cleanly.
    """
    if isinstance(stretch_ms, bool) or stretch_ms <= 0:
        raise ValueError(f"stretch_ms must be a positive integer, got {stretch_ms!r}")
    non_empty = [seg for seg in segments if seg.frames]
    shared_ms = _shared_file_clock_ms(non_empty)

    out: list[tuple[EpisodeSegment, int]] = []
    next_seg_idx_by_key: dict[EpisodeKey, int] = {}
    for seg in non_empty:
        runs: list[tuple[int, list[TrajectoryFrame], list[int]]] = []
        for frame, f_idx in zip(seg.frames, seg.frame_indices, strict=True):
            bucket = shared_ms[f_idx] // stretch_ms
            if not runs or runs[-1][0] != bucket:
                runs.append((bucket, [frame], [f_idx]))
            else:
                runs[-1][1].append(frame)
                runs[-1][2].append(f_idx)

        base_idx = next_seg_idx_by_key.get(seg.key, 0)
        for run_i, (bucket, run_frames, run_indices) in enumerate(runs):
            cut_at_end = (run_i + 1 < len(runs)) or seg.cut_by_exclusion
            started_after_cut = (run_i > 0) or seg.started_after_cut
            if cut_at_end:
                truncated = True
                terminated = False
            else:
                truncated = seg.truncated
                terminated = seg.terminated
            out.append(
                (
                    EpisodeSegment(
                        key=seg.key,
                        segment_index=base_idx + run_i,
                        frames=tuple(run_frames),
                        frame_indices=tuple(run_indices),
                        truncated=truncated,
                        terminated=terminated,
                        cut_by_exclusion=cut_at_end,
                        started_after_cut=started_after_cut,
                    ),
                    bucket,
                )
            )
        next_seg_idx_by_key[seg.key] = base_idx + len(runs)
    return out


@dataclass(frozen=True, slots=True)
class SlotStuckStats:
    """Per-slot (`agent_id`) stuck and standing-still-with-target summary."""

    slot: int
    total_ticks: int
    total_sec: float
    stuck_ticks: int
    stuck_sec: float
    max_stuck_run_sec: float
    first_stuck_frame: int | None
    first_stuck_tick: int | None
    last_stuck_frame: int | None
    last_stuck_tick: int | None
    still_with_target_ticks: int
    still_with_target_sec: float
    max_still_with_target_run_sec: float
    still_with_target_out_of_melee_ticks: int
    still_with_target_out_of_melee_sec: float
    max_still_out_of_melee_run_sec: float
    max_still_out_of_melee_start_frame: int | None
    max_still_out_of_melee_start_tick: int | None

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(frozen=True, slots=True)
class RecordingStuckReport:
    """Per-slot stuck and still-with-target safety check for a recording."""

    frames_checked: int
    slots: tuple[SlotStuckStats, ...]
    warnings: tuple[str, ...]

    def to_dict(self) -> dict[str, Any]:
        return {
            "frames_checked": self.frames_checked,
            "slots": [s.to_dict() for s in self.slots],
            "warnings": list(self.warnings),
        }


def _tick_duration_sec(prev: TrajectoryFrame | None, curr: TrajectoryFrame) -> float:
    if prev is not None and curr.tick_id == prev.tick_id + 1:
        dt_ms = curr.obs.tick_ms - prev.obs.tick_ms
        if 0 < dt_ms <= _MAX_CONTIGUOUS_TICK_MS:
            return dt_ms / 1000.0
    return _NOMINAL_TICK_SEC


def _is_standing_still(prev: TrajectoryFrame | None, curr: TrajectoryFrame) -> bool:
    vel = curr.obs.self_state.vel
    if all(math.isfinite(c) for c in vel):
        speed = math.sqrt(vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2])
        if speed >= _STILL_SPEED_EPS:
            return False
    if prev is not None and curr.tick_id == prev.tick_id + 1:
        p0 = prev.obs.self_state.pos
        p1 = curr.obs.self_state.pos
        if all(math.isfinite(c) for c in (*p0, *p1)) and math.dist(p0, p1) > _STILL_POS_DELTA_EPS:
            return False
    return True


def check_recording_stuck_safety(
    frames: Sequence[TrajectoryFrame],
    *,
    source: str = "",
    frame_indices: Sequence[int] | None = None,
    stuck_warn_sec: float = 5.0,
    still_out_of_melee_warn_sec: float = 10.0,
    still_with_target_warn_sec: float = 60.0,
) -> RecordingStuckReport:
    """Report per-slot `stuck` time and standing-still-with-target time to catch stalled agents.

    Distinguishes standing still while fighting in melee range (`still_with_target_sec`)
    from standing still with a living target outside melee range
    (`still_with_target_out_of_melee_sec`), and checks both velocity and position delta so
    moving ticks with zeroed velocity do not count as standing still.
    """
    if frame_indices is not None and len(frame_indices) != len(frames):
        raise ValueError(
            f"frame_indices length ({len(frame_indices)}) must match frames length ({len(frames)})"
        )
    indices = frame_indices if frame_indices is not None else range(len(frames))

    by_slot_ep: dict[int, dict[EpisodeKey, list[tuple[int, TrajectoryFrame]]]] = defaultdict(
        lambda: defaultdict(list)
    )
    for file_idx, frame in zip(indices, frames, strict=True):
        key: EpisodeKey = (frame.agent_id, frame.session_id, frame.episode_id)
        by_slot_ep[frame.agent_id][key].append((int(file_idx), frame))

    label = f" in {source}" if source else ""
    slot_reports: list[SlotStuckStats] = []
    warnings: list[str] = []

    for slot in sorted(by_slot_ep.keys()):
        total_ticks = 0
        total_sec = 0.0
        stuck_ticks = 0
        stuck_sec = 0.0
        max_stuck_run = 0.0
        first_stuck_frame: int | None = None
        first_stuck_tick: int | None = None
        last_stuck_frame: int | None = None
        last_stuck_tick: int | None = None

        still_tgt_ticks = 0
        still_tgt_sec = 0.0
        max_still_tgt_run = 0.0

        still_oor_ticks = 0
        still_oor_sec = 0.0
        max_still_oor_run = 0.0
        max_oor_start_frame: int | None = None
        max_oor_start_tick: int | None = None

        ep_map = by_slot_ep[slot]
        for key in sorted(ep_map.keys()):
            ep_items = ep_map[key]
            ep_items.sort(key=lambda item: item[1].tick_id)
            prev_frame: TrajectoryFrame | None = None
            cur_stuck_run = 0.0
            cur_still_tgt_run = 0.0
            cur_still_oor_run = 0.0
            cur_oor_start_frame: int | None = None
            cur_oor_start_tick: int | None = None

            for file_idx, frame in ep_items:
                contiguous = prev_frame is not None and frame.tick_id == prev_frame.tick_id + 1
                if not contiguous:
                    cur_stuck_run = 0.0
                    cur_still_tgt_run = 0.0
                    cur_still_oor_run = 0.0
                    cur_oor_start_frame = None
                    cur_oor_start_tick = None

                dt = _tick_duration_sec(prev_frame, frame)
                total_ticks += 1
                total_sec += dt

                obs = frame.obs
                if obs.self_state.stuck:
                    stuck_ticks += 1
                    stuck_sec += dt
                    cur_stuck_run += dt
                    if cur_stuck_run > max_stuck_run:
                        max_stuck_run = cur_stuck_run
                    if first_stuck_frame is None:
                        first_stuck_frame = file_idx
                        first_stuck_tick = frame.tick_id
                    last_stuck_frame = file_idx
                    last_stuck_tick = frame.tick_id
                else:
                    cur_stuck_run = 0.0

                has_live_target = (
                    obs.self_state.posture != "Dead"
                    and obs.target is not None
                    and obs.target.posture != "Dead"
                )
                still = has_live_target and _is_standing_still(prev_frame, frame)
                if still:
                    still_tgt_ticks += 1
                    still_tgt_sec += dt
                    cur_still_tgt_run += dt
                    if cur_still_tgt_run > max_still_tgt_run:
                        max_still_tgt_run = cur_still_tgt_run

                    assert obs.target is not None
                    if not obs.target.in_melee_range:
                        if cur_oor_start_frame is None:
                            cur_oor_start_frame = file_idx
                            cur_oor_start_tick = frame.tick_id
                        still_oor_ticks += 1
                        still_oor_sec += dt
                        cur_still_oor_run += dt
                        if cur_still_oor_run > max_still_oor_run:
                            max_still_oor_run = cur_still_oor_run
                            max_oor_start_frame = cur_oor_start_frame
                            max_oor_start_tick = cur_oor_start_tick
                    else:
                        cur_still_oor_run = 0.0
                        cur_oor_start_frame = None
                        cur_oor_start_tick = None
                else:
                    cur_still_tgt_run = 0.0
                    cur_still_oor_run = 0.0
                    cur_oor_start_frame = None
                    cur_oor_start_tick = None

                prev_frame = frame

        stats = SlotStuckStats(
            slot=slot,
            total_ticks=total_ticks,
            total_sec=round(total_sec, 3),
            stuck_ticks=stuck_ticks,
            stuck_sec=round(stuck_sec, 3),
            max_stuck_run_sec=round(max_stuck_run, 3),
            first_stuck_frame=first_stuck_frame,
            first_stuck_tick=first_stuck_tick,
            last_stuck_frame=last_stuck_frame,
            last_stuck_tick=last_stuck_tick,
            still_with_target_ticks=still_tgt_ticks,
            still_with_target_sec=round(still_tgt_sec, 3),
            max_still_with_target_run_sec=round(max_still_tgt_run, 3),
            still_with_target_out_of_melee_ticks=still_oor_ticks,
            still_with_target_out_of_melee_sec=round(still_oor_sec, 3),
            max_still_out_of_melee_run_sec=round(max_still_oor_run, 3),
            max_still_out_of_melee_start_frame=max_oor_start_frame,
            max_still_out_of_melee_start_tick=max_oor_start_tick,
        )
        slot_reports.append(stats)

        reasons: list[str] = []
        if stats.stuck_sec >= stuck_warn_sec:
            reasons.append(
                f"stuck={stats.stuck_sec:.1f}s (max_run={stats.max_stuck_run_sec:.1f}s, "
                f"first_frame={stats.first_stuck_frame}, first_tick={stats.first_stuck_tick})"
            )
        if stats.max_still_out_of_melee_run_sec >= still_out_of_melee_warn_sec:
            reasons.append(
                f"still_with_target_out_of_melee={stats.still_with_target_out_of_melee_sec:.1f}s "
                f"(max_run={stats.max_still_out_of_melee_run_sec:.1f}s, "
                f"start_frame={stats.max_still_out_of_melee_start_frame}, "
                f"start_tick={stats.max_still_out_of_melee_start_tick})"
            )
        if stats.max_still_with_target_run_sec >= still_with_target_warn_sec:
            reasons.append(
                f"still_with_target={stats.still_with_target_sec:.1f}s "
                f"(max_run={stats.max_still_with_target_run_sec:.1f}s)"
            )
        if reasons:
            warnings.append(f"Slot {slot}{label} stalled: " + "; ".join(reasons))

    return RecordingStuckReport(
        frames_checked=len(frames),
        slots=tuple(slot_reports),
        warnings=tuple(warnings),
    )


@dataclass(frozen=True, slots=True)
class SlotSelfVelocityStats:
    """Per-slot consistency check between `self_state.vel` and `(pos_t - pos_{t-1}) / dt`."""

    slot: int
    transitions_checked: int
    jumps_skipped: int
    mismatch_ticks: int
    first_mismatch_frame: int | None
    first_mismatch_tick: int | None
    first_reported_speed: float | None
    first_implied_speed: float | None
    max_speed_error: float

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(frozen=True, slots=True)
class RecordingSelfVelocityReport:
    """Recording-level check that reported self velocity matches position deltas over time."""

    frames_checked: int
    slots: tuple[SlotSelfVelocityStats, ...]
    warnings: tuple[str, ...]

    def to_dict(self) -> dict[str, Any]:
        return {
            "frames_checked": self.frames_checked,
            "slots": [s.to_dict() for s in self.slots],
            "warnings": list(self.warnings),
        }


def _is_non_locomotion_jump(
    prev: TrajectoryFrame,
    curr: TrajectoryFrame,
    dist: float,
    jump_dist_threshold: float,
) -> bool:
    if curr.episode_reset or curr.recurrent_reset:
        return True
    if curr.obs.admission_id != prev.obs.admission_id or curr.obs.zone != prev.obs.zone:
        return True
    if prev.obs.self_state.posture == "Dead" or curr.obs.self_state.posture == "Dead":
        return True
    if any(ev.kind in _JUMP_EVENT_KINDS for ev in curr.obs.events):
        return True
    return dist > jump_dist_threshold


def check_recording_self_velocity_consistency(
    frames: Sequence[TrajectoryFrame],
    *,
    source: str = "",
    frame_indices: Sequence[int] | None = None,
    abs_tol: float = 2.0,
    rel_tol: float = 0.25,
    min_mismatch_ticks: int = 5,
    jump_dist_threshold: float = _SELF_VEL_JUMP_DIST,
) -> RecordingSelfVelocityReport:
    """Verify per slot that `self_state.vel` matches `(pos_t - pos_{t-1}) / dt`.

    Skips non-contiguous ticks and non-locomotion jumps (zone changes, respawns, deaths,
    episode/recurrent resets, and teleports exceeding `jump_dist_threshold`). Warns per slot
    when at least `min_mismatch_ticks` transitions disagree, naming the slot, mismatch count,
    and first offending frame/tick.
    """
    if frame_indices is not None and len(frame_indices) != len(frames):
        raise ValueError(
            f"frame_indices length ({len(frame_indices)}) must match frames length ({len(frames)})"
        )
    indices = frame_indices if frame_indices is not None else range(len(frames))

    by_slot_ep: dict[int, dict[EpisodeKey, list[tuple[int, TrajectoryFrame]]]] = defaultdict(
        lambda: defaultdict(list)
    )
    for file_idx, frame in zip(indices, frames, strict=True):
        key: EpisodeKey = (frame.agent_id, frame.session_id, frame.episode_id)
        by_slot_ep[frame.agent_id][key].append((int(file_idx), frame))

    label = f" in {source}" if source else ""
    slot_reports: list[SlotSelfVelocityStats] = []
    warnings: list[str] = []

    for slot in sorted(by_slot_ep.keys()):
        checked = 0
        jumps_skipped = 0
        mismatches = 0
        first_frame: int | None = None
        first_tick: int | None = None
        first_rep_spd: float | None = None
        first_imp_spd: float | None = None
        max_err = 0.0

        ep_map = by_slot_ep[slot]
        for key in sorted(ep_map.keys()):
            ep_items = ep_map[key]
            ep_items.sort(key=lambda item: item[1].tick_id)
            for (_, prev), (curr_idx, curr) in zip(ep_items, ep_items[1:], strict=False):
                if curr.tick_id != prev.tick_id + 1:
                    continue
                dt_ms = curr.obs.tick_ms - prev.obs.tick_ms
                if dt_ms <= 0 or dt_ms > _MAX_CONTIGUOUS_TICK_MS:
                    continue

                p0 = prev.obs.self_state.pos
                p1 = curr.obs.self_state.pos
                vel = curr.obs.self_state.vel
                if not all(math.isfinite(c) for c in (*p0, *p1)):
                    continue

                dist = math.dist(p0, p1)
                if _is_non_locomotion_jump(prev, curr, dist, jump_dist_threshold):
                    jumps_skipped += 1
                    continue

                checked += 1
                dt_sec = dt_ms / 1000.0
                implied_vel = (
                    (p1[0] - p0[0]) / dt_sec,
                    (p1[1] - p0[1]) / dt_sec,
                    (p1[2] - p0[2]) / dt_sec,
                )
                implied_spd = dist / dt_sec

                if not all(math.isfinite(c) for c in vel):
                    err = float("inf")
                    rep_spd = float("nan")
                    is_mismatch = True
                else:
                    rep_spd = math.sqrt(vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2])
                    err = math.dist(vel, implied_vel)
                    tol = max(abs_tol, rel_tol * max(rep_spd, implied_spd))
                    is_mismatch = err > tol

                if math.isfinite(err) and err > max_err:
                    max_err = err
                if is_mismatch:
                    mismatches += 1
                    if first_frame is None:
                        first_frame = curr_idx
                        first_tick = curr.tick_id
                        first_rep_spd = round(rep_spd, 2) if math.isfinite(rep_spd) else None
                        first_imp_spd = round(implied_spd, 2)

        stats = SlotSelfVelocityStats(
            slot=slot,
            transitions_checked=checked,
            jumps_skipped=jumps_skipped,
            mismatch_ticks=mismatches,
            first_mismatch_frame=first_frame,
            first_mismatch_tick=first_tick,
            first_reported_speed=first_rep_spd,
            first_implied_speed=first_imp_spd,
            max_speed_error=round(max_err, 3),
        )
        slot_reports.append(stats)

        if mismatches >= min_mismatch_ticks:
            warnings.append(
                f"Slot {slot}{label} self_state.vel disagrees with position delta on "
                f"{mismatches}/{checked} ticks (first_frame={first_frame}, "
                f"first_tick={first_tick}, reported={first_rep_spd} u/s vs "
                f"implied={first_imp_spd} u/s, max_err={stats.max_speed_error:.1f} u/s)"
            )

    return RecordingSelfVelocityReport(
        frames_checked=len(frames),
        slots=tuple(slot_reports),
        warnings=tuple(warnings),
    )


def inspect_recording(eqtraj_path: Path | str) -> dict[str, Any]:
    """Run integrity, revision, exclusion, velocity, and per-slot stuck checks on one file."""
    path = Path(eqtraj_path)
    res = read_eqtraj_checked(path)
    integrity = check_recording_integrity(path, res)
    exclusions = read_recording_exclusions(path)
    raw_stuck = check_recording_stuck_safety(res.frames, source=path.name)

    applied = apply_recording_exclusions(
        res.frames, exclusions, source=path.name, require_contiguous_ticks=False
    )
    kept_frames = [f for seg in applied.segments for f in seg.frames]
    kept_indices = [i for seg in applied.segments for i in seg.frame_indices]
    vel = check_recording_velocity_sanity(kept_frames, source=path.name)
    self_vel = check_recording_self_velocity_consistency(
        kept_frames, source=path.name, frame_indices=kept_indices
    )
    kept_stuck = check_recording_stuck_safety(
        kept_frames, source=path.name, frame_indices=kept_indices
    )
    return {
        "file": path.name,
        "clean": integrity.clean,
        "integrity_reason": integrity.reason,
        "observation_revision": (
            None if integrity.report is None else integrity.report.observation_revision
        ),
        "group_lines_spoken": (
            None if integrity.report is None else integrity.report.group_lines_spoken
        ),
        "frames_total": len(res.frames),
        "frames_excluded": applied.excluded_frame_count,
        "frames_kept": applied.kept_frame_count,
        "segments": [
            {
                "key": list(seg.key),
                "segment_index": seg.segment_index,
                "frames": len(seg.frames),
                "first_tick": seg.frames[0].tick_id,
                "last_tick": seg.frames[-1].tick_id,
                "truncated": seg.truncated,
                "terminated": seg.terminated,
                "cut_by_exclusion": seg.cut_by_exclusion,
            }
            for seg in applied.segments
        ],
        "velocity_warnings": list(vel.warnings),
        "self_velocity_consistency": self_vel.to_dict(),
        "stuck_before_exclusions": raw_stuck.to_dict(),
        "stuck_after_exclusions": kept_stuck.to_dict(),
    }


def check_recording_integrity(
    eqtraj_path: Path | str,
    read_result: EqtrajReadResult,
) -> RecordingIntegrityCheck:
    """Verify a `.eqtraj` file against its `.report.json` sidecar without discarding it.

    A clean close requires the sidecar to exist and parse cleanly, `lost == 0`,
    `error is None`, no stream truncation, `report.bytes == file_size`, and
    `report.frames == len(read_result.frames)`. Any mismatch, loss, error, or
    missing/unreadable sidecar marks `clean=False` with a diagnostic `reason` so
    training loaders can drop only the last episode per session and warn.
    """
    path = Path(eqtraj_path)
    actual_bytes = path.stat().st_size
    parsed_frames = len(read_result.frames)

    try:
        report = read_recording_report(path)
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        return RecordingIntegrityCheck(
            clean=False,
            report=None,
            actual_bytes=actual_bytes,
            parsed_frames=parsed_frames,
            reason=f"invalid report sidecar ({exc})",
        )

    if report is None:
        return RecordingIntegrityCheck(
            clean=False,
            report=None,
            actual_bytes=actual_bytes,
            parsed_frames=parsed_frames,
            reason="missing report sidecar",
        )

    reasons: list[str] = []
    if read_result.truncated:
        reasons.append(f"truncated stream ({read_result.truncation_reason or 'unexpected EOF'})")
    if report.lost > 0:
        reasons.append(f"lost={report.lost}")
    if report.error is not None:
        reasons.append(f"error={report.error!r}")
    if report.bytes != actual_bytes:
        reasons.append(f"bytes mismatch (report={report.bytes}, file={actual_bytes})")
    if report.frames != parsed_frames:
        reasons.append(f"frames mismatch (report={report.frames}, parsed={parsed_frames})")

    if reasons:
        return RecordingIntegrityCheck(
            clean=False,
            report=report,
            actual_bytes=actual_bytes,
            parsed_frames=parsed_frames,
            reason="; ".join(reasons),
        )
    return RecordingIntegrityCheck(
        clean=True,
        report=report,
        actual_bytes=actual_bytes,
        parsed_frames=parsed_frames,
        reason=None,
    )


def drop_last_episode_per_session(
    frames: Sequence[TrajectoryFrame],
) -> tuple[list[TrajectoryFrame], list[EpisodeKey]]:
    """Drop the highest `episode_id` for each `(agent_id, session_id)` present in `frames`.

    Because the Rust writer stops at the first loss, every episode preceding the
    final episode of each session is complete and kept.
    """
    max_ep_by_session: dict[SessionKey, int] = {}
    for frame in frames:
        skey: SessionKey = (frame.agent_id, frame.session_id)
        prev = max_ep_by_session.get(skey)
        if prev is None or frame.episode_id > prev:
            max_ep_by_session[skey] = frame.episode_id

    dropped_keys = sorted((aid, sid, ep_id) for (aid, sid), ep_id in max_ep_by_session.items())
    dropped_set = set(dropped_keys)
    kept = [
        frame
        for frame in frames
        if (frame.agent_id, frame.session_id, frame.episode_id) not in dropped_set
    ]
    return kept, dropped_keys


@dataclass(frozen=True, slots=True)
class EqtrajReadResult:
    """Result of reading an `.eqtraj` file, preserving all complete frames even if truncated."""

    header: TrajectoryFileHeader
    frames: list[TrajectoryFrame]
    truncated: bool = False
    truncation_reason: str | None = None


def write_eqtraj(
    target: Path | str | BinaryIO,
    header: TrajectoryFileHeader,
    frames: Iterable[TrajectoryFrame],
    *,
    single_float: bool = False,
    zstd_flush_every: int = 50,
) -> int:
    """Write an `EQTRJ001` trajectory file (raw or zstd-compressed frames).

    When `header.zstd_compressed` is True, flushes a zstd block every `zstd_flush_every` frames
    (default 50 = ~5 s at 10 Hz) so crash-truncated files preserve earlier complete frames.
    Returns the number of frames written.
    """
    owns_stream = isinstance(target, (str, Path))
    stream: BinaryIO = open(target, "wb") if owns_stream else target  # noqa: SIM115
    count = 0
    try:
        stream.write(EQTRAJ_MAGIC)
        stream.write(pack_length_prefixed(encode_msgpack(header, single_float=single_float)))

        if header.zstd_compressed:
            compressor = zstd.ZstdCompressor()
            with compressor.stream_writer(stream, closefd=False) as zout:
                for frame in frames:
                    zout.write(
                        pack_length_prefixed(encode_msgpack(frame, single_float=single_float))
                    )
                    count += 1
                    if zstd_flush_every > 0 and count % zstd_flush_every == 0:
                        zout.flush(zstd.FLUSH_BLOCK)
        else:
            for frame in frames:
                stream.write(pack_length_prefixed(encode_msgpack(frame, single_float=single_float)))
                count += 1
        return count
    finally:
        if owns_stream:
            stream.close()


def read_eqtraj_header(stream: BinaryIO) -> TrajectoryFileHeader:
    """Read and validate the 8-byte `EQTRJ001` magic and `TrajectoryFileHeader`."""
    try:
        magic = read_exact(stream, len(EQTRAJ_MAGIC))
    except EOFError as exc:
        raise ValueError("Empty or truncated .eqtraj file (missing EQTRJ001 magic)") from exc
    if magic != EQTRAJ_MAGIC:
        raise ValueError(f"Invalid .eqtraj magic {magic!r} (expected {EQTRAJ_MAGIC!r})")

    header_payload = read_length_prefixed(stream)
    if header_payload is None:
        raise ValueError("Missing TrajectoryFileHeader after EQTRJ001 magic")
    return TrajectoryFileHeader.from_wire(decode_msgpack(header_payload))


def _iter_zstd_frames(
    stream: BinaryIO,
    truncation_out: list[str],
) -> Iterator[TrajectoryFrame]:
    """Stream-decompress one or more concatenated zstd frames, recovering complete records."""
    dctx = zstd.ZstdDecompressor()
    decomp = dctx.decompressobj()
    buf = bytearray()
    pending = b""
    stream_eof = False
    zstd_error: str | None = None
    saw_any_input = False

    def _drain_complete() -> Iterator[TrajectoryFrame]:
        while len(buf) >= _FRAME_HEADER.size:
            (frame_len,) = _FRAME_HEADER.unpack_from(buf, 0)
            if frame_len > MAX_IPC_FRAME_BYTES:
                raise ValueError(
                    f"Frame length {frame_len} exceeds MAX_IPC_FRAME_BYTES ({MAX_IPC_FRAME_BYTES})"
                )
            total = _FRAME_HEADER.size + frame_len
            if len(buf) < total:
                break
            payload = bytes(buf[_FRAME_HEADER.size : total])
            del buf[:total]
            yield TrajectoryFrame.from_wire(decode_msgpack(payload))

    while True:
        yield from _drain_complete()

        if zstd_error is not None:
            truncation_out.append(zstd_error)
            break

        if decomp.eof:
            if decomp.unused_data:
                pending = decomp.unused_data + pending
            if not pending and not stream_eof:
                nxt = stream.read(_ZSTD_READ_CHUNK_BYTES)
                if nxt:
                    pending = nxt
                else:
                    stream_eof = True
            if pending:
                decomp = dctx.decompressobj()
            else:
                if buf:
                    truncation_out.append(
                        f"truncated trailing zstd frame ({len(buf)} leftover bytes)"
                    )
                break

        if pending:
            chunk = pending
            pending = b""
        else:
            chunk = stream.read(_ZSTD_READ_CHUNK_BYTES)
            if not chunk:
                stream_eof = True
                try:
                    tail = decomp.flush()
                    if tail:
                        buf.extend(tail)
                except zstd.ZstdError as exc:
                    zstd_error = f"truncated zstd stream: {exc}"
                    continue
                yield from _drain_complete()
                if buf:
                    truncation_out.append(
                        f"truncated trailing zstd frame ({len(buf)} leftover bytes)"
                    )
                elif saw_any_input and not decomp.eof:
                    truncation_out.append(
                        "zstd stream ended before frame epilogue (truncated file)"
                    )
                break

        saw_any_input = True
        try:
            decompressed = decomp.decompress(chunk)
        except zstd.ZstdError as exc:
            zstd_error = f"truncated or corrupt zstd stream: {exc}"
            continue
        if decompressed:
            buf.extend(decompressed)


def _iter_raw_frames(
    stream: BinaryIO,
    truncation_out: list[str],
) -> Iterator[TrajectoryFrame]:
    """Yield every complete uncompressed frame, recording truncation on premature EOF."""
    while True:
        try:
            payload = read_length_prefixed(stream)
        except EOFError as exc:
            truncation_out.append(f"truncated uncompressed frame: {exc}")
            break
        if payload is None:
            break
        try:
            raw = decode_msgpack(payload)
        except (msgpack.OutOfData, msgpack.ExtraData, msgpack.UnpackException, ValueError) as exc:
            truncation_out.append(f"truncated or corrupt MessagePack frame: {exc}")
            break
        yield TrajectoryFrame.from_wire(raw)


def iter_eqtraj(
    source: Path | str | BinaryIO | bytes,
    *,
    strict: bool = False,
) -> tuple[TrajectoryFileHeader, Iterator[TrajectoryFrame]]:
    """Open an `.eqtraj` file/buffer and return `(header, frame_iterator)`.

    By default (`strict=False`), yields every complete frame from a truncated raw or zstd
    recording and logs a warning describing the truncation. Pass `strict=True` to raise
    `EOFError` after yielding the complete frames when truncation is detected.
    """
    if isinstance(source, (bytes, bytearray, memoryview)):
        stream: BinaryIO = io.BytesIO(source)
        owns_stream = True
    elif isinstance(source, (str, Path)):
        stream = open(source, "rb")  # noqa: SIM115
        owns_stream = True
    else:
        stream = source
        owns_stream = False

    try:
        header = read_eqtraj_header(stream)
    except Exception:
        if owns_stream:
            stream.close()
        raise

    def _frame_gen() -> Iterator[TrajectoryFrame]:
        truncation_reasons: list[str] = []
        yielded = 0
        try:
            inner = (
                _iter_zstd_frames(stream, truncation_reasons)
                if header.zstd_compressed
                else _iter_raw_frames(stream, truncation_reasons)
            )
            for frame in inner:
                yielded += 1
                yield frame
            if truncation_reasons:
                reason = truncation_reasons[0]
                LOGGER.warning(
                    "Truncated .eqtraj file after %d complete frames: %s", yielded, reason
                )
                if strict:
                    raise EOFError(
                        f"Truncated .eqtraj file after {yielded} complete frames: {reason}"
                    )
        finally:
            if owns_stream:
                stream.close()

    return header, _frame_gen()


def read_eqtraj_checked(source: Path | str | BinaryIO | bytes) -> EqtrajReadResult:
    """Read an `.eqtraj` file, returning all complete frames plus explicit truncation status."""
    if isinstance(source, (bytes, bytearray, memoryview)):
        stream: BinaryIO = io.BytesIO(source)
        owns_stream = True
    elif isinstance(source, (str, Path)):
        stream = open(source, "rb")  # noqa: SIM115
        owns_stream = True
    else:
        stream = source
        owns_stream = False

    truncation_reasons: list[str] = []
    try:
        header = read_eqtraj_header(stream)
        inner = (
            _iter_zstd_frames(stream, truncation_reasons)
            if header.zstd_compressed
            else _iter_raw_frames(stream, truncation_reasons)
        )
        frames = list(inner)
    finally:
        if owns_stream:
            stream.close()

    if truncation_reasons:
        reason = truncation_reasons[0]
        LOGGER.warning("Truncated .eqtraj file after %d complete frames: %s", len(frames), reason)
        return EqtrajReadResult(
            header=header, frames=frames, truncated=True, truncation_reason=reason
        )
    return EqtrajReadResult(header=header, frames=frames, truncated=False, truncation_reason=None)


def read_eqtraj(
    source: Path | str | BinaryIO | bytes,
    *,
    strict: bool = False,
) -> tuple[TrajectoryFileHeader, list[TrajectoryFrame]]:
    """Read an entire `.eqtraj` file or byte buffer into memory, preserving complete frames."""
    result = read_eqtraj_checked(source)
    if strict and result.truncated:
        raise EOFError(
            f"Truncated .eqtraj file after {len(result.frames)} complete frames: "
            f"{result.truncation_reason}"
        )
    return result.header, result.frames


def validate_training_header(header: TrajectoryFileHeader, *, source: str = "") -> None:
    """Reject trajectory headers that opt into debug text (`debug_text_included=True`)."""
    if header.debug_text_included:
        label = f" in {source}" if source else ""
        raise ValueError(
            f"Refusing debug_text_included=True trajectory for training{label}; "
            "training requires privacy-filtered recordings"
        )


def validate_frame_privacy(frame: TrajectoryFrame, *, source: str = "") -> None:
    """Reject a frame carrying unstripped names, chat, or camp-filter text.

    Raises `ValueError` naming only the offending field (never echoing raw text).
    Camp filter lists accept arbitrary CLI text and are treated as sensitive until
    redacted by the writer.
    """
    label = f" in {source}" if source else ""
    loc = (
        f"(agent_id={frame.agent_id}, session_id={frame.session_id}, "
        f"episode_id={frame.episode_id}, tick_id={frame.tick_id}){label}"
    )
    obs = frame.obs
    if obs.target is not None and obs.target.name:
        raise ValueError(f"Unstripped obs.target.name at {loc}")
    if any(actor.name for actor in obs.nearby):
        raise ValueError(f"Unstripped obs.nearby[*].name at {loc}")
    if any(member.name for member in obs.group):
        raise ValueError(f"Unstripped obs.group[*].name at {loc}")
    if obs.pending_invite is not None and obs.pending_invite.inviter:
        raise ValueError(f"Unstripped obs.pending_invite.inviter at {loc}")
    if obs.goal.camp_filter.allowed_names:
        raise ValueError(f"Non-empty obs.goal.camp_filter.allowed_names at {loc}")
    if obs.goal.camp_filter.excluded_names:
        raise ValueError(f"Non-empty obs.goal.camp_filter.excluded_names at {loc}")
    if any(ev.kind == "Chat" for ev in obs.events):
        raise ValueError(f"Unstripped AgentEvent::Chat in obs.events at {loc}")
    if any(act.kind == "Chat" for act in frame.intent.social):
        raise ValueError(f"Unstripped SocialAction::Chat in intent.social at {loc}")


def validate_episode_continuity(
    key: EpisodeKey,
    ep_frames: Sequence[TrajectoryFrame],
    *,
    allow_gaps: bool = False,
) -> None:
    """Reject duplicate `tick_id` values and, unless `allow_gaps=True`, non-contiguous steps."""
    for prev, curr in zip(ep_frames, ep_frames[1:], strict=False):
        if curr.tick_id == prev.tick_id:
            raise ValueError(
                f"Duplicate tick_id={curr.tick_id} in episode {key} "
                "(check for merged files with a colliding session_id)"
            )
        if not allow_gaps and curr.tick_id != prev.tick_id + 1:
            raise ValueError(
                f"Non-contiguous tick_id in episode {key}: "
                f"{prev.tick_id} -> {curr.tick_id} (expected {prev.tick_id + 1}; "
                "missing frames or resumed episode without bumping episode_id)"
            )


def group_episodes(
    frames: Iterable[TrajectoryFrame],
    *,
    require_contiguous_ticks: bool = False,
) -> dict[EpisodeKey, list[TrajectoryFrame]]:
    """Group trajectory frames by `(agent_id, session_id, episode_id)` in tick order.

    Raises `ValueError` if duplicate `tick_id` values appear inside the same episode key
    (e.g., if two recordings with a colliding `session_id` were merged). Pass
    `require_contiguous_ticks=True` (used by training loaders) to also reject `tick_id`
    gaps within an episode while keeping diagnostic grouping permissive.
    """
    grouped: dict[EpisodeKey, list[TrajectoryFrame]] = defaultdict(list)
    for frame in frames:
        key: EpisodeKey = (frame.agent_id, frame.session_id, frame.episode_id)
        grouped[key].append(frame)
    for key, ep_frames in grouped.items():
        ep_frames.sort(key=lambda f: f.tick_id)
        validate_episode_continuity(key, ep_frames, allow_gaps=not require_contiguous_ticks)
    return dict(grouped)


def split_episodes_by_id(
    episodes: dict[EpisodeKey, list[TrajectoryFrame]],
    *,
    val_fraction: float = 0.1,
    seed: int = 0,
) -> tuple[list[EpisodeKey], list[EpisodeKey]]:
    """Split complete episodes into disjoint train/val sets (never splitting frames inside one).

    When `len(episodes) >= 2` and `val_fraction > 0`, guarantees at least 1 validation episode
    and at least 1 training episode.
    """
    if not 0.0 <= val_fraction < 1.0:
        raise ValueError(f"val_fraction must be in [0.0, 1.0), got {val_fraction}")
    keys = sorted(episodes.keys())
    if not keys or val_fraction == 0.0:
        return keys, []
    if len(keys) == 1:
        return keys, []

    rng = random.Random(seed)
    shuffled = list(keys)
    rng.shuffle(shuffled)
    n_val = max(1, min(len(shuffled) - 1, round(len(shuffled) * val_fraction)))
    val_keys = sorted(shuffled[:n_val])
    train_keys = sorted(shuffled[n_val:])
    return train_keys, val_keys


def _build_inspect_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Inspect `.eqtraj` recordings for integrity, exclusions, velocity, and stuck slots."
        )
    )
    parser.add_argument("paths", nargs="+", help="One or more `.eqtraj` files to inspect.")
    return parser


def main(argv: list[str] | None = None) -> None:
    """CLI entrypoint for `python -m eq_agent_trainer.dataset <file.eqtraj> ...`."""
    args = _build_inspect_parser().parse_args(argv)
    reports = [inspect_recording(p) for p in args.paths]
    print(json.dumps(reports[0] if len(reports) == 1 else reports, indent=2))


if __name__ == "__main__":
    main()
