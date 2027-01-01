"""`.eqtraj` trajectory reader, writer, and episode-level dataset utilities."""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import logging
import math
import os
import random
import struct
from bisect import bisect_right
from collections import defaultdict
from collections.abc import Iterable, Iterator, Sequence
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, BinaryIO, Literal

import msgpack
import zstandard as zstd

from eq_agent_trainer.constants import (
    COMPAT_OBSERVATION_REVISIONS,
    EQTRAJ_MAGIC,
    MAX_IPC_FRAME_BYTES,
    SOLO_COMPAT_OBSERVATION_REVISION,
)
from eq_agent_trainer.contract import (
    ActorObs,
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
SPLIT_MANIFEST_VERSION = 1
_FRAME_HEADER = struct.Struct(">I")
_ZSTD_READ_CHUNK_BYTES = 65_536
_NOMINAL_TICK_SEC = 0.1
_MAX_CONTIGUOUS_TICK_MS = 5_000
_STILL_SPEED_EPS = 0.05
_STILL_POS_DELTA_EPS = 0.05
_JUMP_EVENT_KINDS: frozenset[str] = frozenset({"ZoneChanged", "SelfRespawned", "SelfDied"})
_SELF_VEL_JUMP_DIST = 25.0
# Matches `SWING_MEMORY = Duration::from_secs(5)` in crates/eq-client-agent/src/goal.rs.
_FIGHT_GAP_MS = 5_000
# A split stretch may end this long after the last frame, so a rounded end still fits.
_SPLIT_END_TOLERANCE_MS = 1_000
_LARGE_FIGHT_MIN_ATTACKERS = 4
_CALM_NEARBY_RADIUS = 60.0
_LOW_HP_PCT_THRESHOLD = 40
# Matches `Phase::Escape` (`stop_radius: 3.0`) in apps/ma-headless/src/run/camp.rs.
_RETREAT_STOP_RADIUS = 3.0
# Default window for counting an action change taken back within one second.
FLICKER_WINDOW_MS = 1_000
# Single-run cap per character and flicker kind in a 20-minute run.
FLICKER_SINGLE_RUN_MAX_CHAR_KIND_COUNT = 20
FlickerVerdict = Literal["fine", "noticed", "too_much"]
_UNKNOWN: Any = object()


class InvalidRecordingGaps(ValueError):
    """The recording cannot safely be split, even in legacy mode."""


@dataclass(frozen=True, slots=True)
class RecordingGap:
    """Consecutive losses after a count of complete records across all slots."""

    after_frames: int
    lost: int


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
    # Optional target tie-break rule version recorded by the heuristic policy (None on older runs).
    target_tie_rule_version: int | None = None
    # Optional count of recorded steps requesting an assist (informational; None on older runs).
    assists_requested: int | None = None
    gaps: tuple[RecordingGap, ...] | None = None

    def __post_init__(self) -> None:
        if self.gaps is not None:
            previous = -1
            for gap in self.gaps:
                if (
                    type(gap.after_frames) is not int
                    or not previous < gap.after_frames <= self.frames
                ):
                    raise InvalidRecordingGaps("gap offsets must increase within [0, frames]")
                if type(gap.lost) is not int or gap.lost <= 0:
                    raise InvalidRecordingGaps("gap lost must be a positive integer")
                previous = gap.after_frames
            # The writer counts every unwritten submission, including a failed tail.
            gap_losses = sum(gap.lost for gap in self.gaps)
            if gap_losses > self.lost:
                raise InvalidRecordingGaps("gap losses exceed report lost")
            if self.error is None and gap_losses != self.lost:
                raise InvalidRecordingGaps("gap losses must sum to report lost")
        if self.target_tie_rule_version is not None and (
            isinstance(self.target_tie_rule_version, bool)
            or not isinstance(self.target_tie_rule_version, int)
            or self.target_tie_rule_version <= 0
        ):
            raise ValueError(
                "RecordingReport field 'target_tie_rule_version' must be a positive integer"
            )
        if self.assists_requested is not None and (
            isinstance(self.assists_requested, bool)
            or not isinstance(self.assists_requested, int)
            or self.assists_requested < 0
        ):
            raise ValueError(
                "RecordingReport field 'assists_requested' must be a non-negative integer"
            )

    def to_dict(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "frames": int(self.frames),
            "bytes": int(self.bytes),
            "lost": int(self.lost),
            "error": self.error,
        }
        if self.observation_revision is not None:
            out["observation_revision"] = int(self.observation_revision)
        if self.group_lines_spoken is not None:
            out["group_lines_spoken"] = bool(self.group_lines_spoken)
        if self.target_tie_rule_version is not None:
            out["target_tie_rule_version"] = int(self.target_tie_rule_version)
        if self.assists_requested is not None:
            out["assists_requested"] = int(self.assists_requested)
        if self.gaps is not None:
            out["gaps"] = [asdict(gap) for gap in self.gaps]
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
        target_tie_rule_version: int | None = None
        if "target_tie_rule_version" in raw and raw["target_tie_rule_version"] is not None:
            tie_val = raw["target_tie_rule_version"]
            if isinstance(tie_val, bool) or not isinstance(tie_val, int) or tie_val <= 0:
                raise ValueError(
                    "RecordingReport field 'target_tie_rule_version' must be a positive integer"
                )
            target_tie_rule_version = tie_val
        assists_requested: int | None = None
        if "assists_requested" in raw and raw["assists_requested"] is not None:
            ar_val = raw["assists_requested"]
            if isinstance(ar_val, bool) or not isinstance(ar_val, int) or ar_val < 0:
                raise ValueError(
                    "RecordingReport field 'assists_requested' must be a non-negative integer"
                )
            assists_requested = ar_val
        gaps = None
        if "gaps" in raw:
            entries = raw["gaps"]
            if not isinstance(entries, list) or not all(isinstance(g, dict) for g in entries):
                raise InvalidRecordingGaps("gaps must be an array of objects")
            gaps = tuple(RecordingGap(g.get("after_frames"), g.get("lost")) for g in entries)
        return cls(
            frames=parsed["frames"],
            bytes=parsed["bytes"],
            lost=parsed["lost"],
            error=err,
            observation_revision=obs_rev,
            group_lines_spoken=group_lines_spoken,
            target_tie_rule_version=target_tie_rule_version,
            assists_requested=assists_requested,
            gaps=gaps,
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

    @property
    def gap_offsets(self) -> tuple[int, ...]:
        """Global boundaries in written frame order, including leading and trailing gaps."""
        if self.report is None or not self.report.gaps:
            return ()
        return tuple(g.after_frames for g in self.report.gaps)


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
    try:
        return RecordingReport.from_dict(raw)
    except ValueError as exc:
        if isinstance(raw, dict) and "gaps" in raw:
            raise InvalidRecordingGaps(f"Invalid gap report: {exc}") from exc
        raise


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
    cut_by_gap: bool = False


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
    gap_offsets: tuple[int, ...] = (),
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
    # Assign spans before grouping by episode or sorting by tick. A gap affects even
    # slots with contiguous ticks or a change of episode at the boundary.
    grouped: dict[tuple[EpisodeKey, int], list[tuple[int, TrajectoryFrame]]] = defaultdict(list)
    first: dict[tuple[int, int], int] = {}
    last: dict[tuple[int, int], int] = {}
    for file_idx, frame in enumerate(frames):
        key: EpisodeKey = (frame.agent_id, frame.session_id, frame.episode_id)
        if key in dropped_set:
            continue
        span = bisect_right(gap_offsets, file_idx)
        grouped[key, span].append((file_idx, frame))
        if gap_offsets:
            first.setdefault((frame.agent_id, span), file_idx)
            last[frame.agent_id, span] = file_idx

    segments: list[EpisodeSegment] = []
    kept_total = 0

    next_index: dict[EpisodeKey, int] = defaultdict(int)
    for key, span in sorted(grouped):
        ep_items = grouped[key, span]
        slot_span = (key[0], span)
        follows_gap = span > 0 and ep_items[0][0] == first[slot_span]
        precedes_gap = span < len(gap_offsets) and ep_items[-1][0] == last[slot_span]
        ep_items.sort(key=lambda item: item[1].tick_id)
        # Reject duplicate tick_ids within this uninterrupted part before exclusions.
        validate_episode_continuity(key, [f for _, f in ep_items], allow_gaps=True)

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
            cut_by_gap = precedes_gap and not cut_at_end
            if cut_at_end or cut_by_gap:
                truncated = True
                terminated = False
            else:
                terminated = any(ev.kind == "SelfDied" for ev in run_frames[-1].obs.events)
                truncated = not terminated

            segments.append(
                EpisodeSegment(
                    key=key,
                    segment_index=next_index[key],
                    frames=tuple(run_frames),
                    frame_indices=tuple(run_indices),
                    truncated=truncated,
                    terminated=terminated,
                    cut_by_exclusion=cut_at_end,
                    started_after_cut=(start_pos > 0 or follows_gap),
                    cut_by_gap=cut_by_gap,
                )
            )
            kept_total += len(run_frames)
            next_index[key] += 1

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
    return _clock_ms(
        sorted(
            (f_idx, seg.key[0], frame.obs.tick_ms)
            for seg in segments
            for f_idx, frame in zip(seg.frame_indices, seg.frames, strict=True)
        )
    )


def _recording_clock_ms(frames: Sequence[TrajectoryFrame]) -> dict[int, int]:
    """Shared clock of a whole recording. It starts at the first recorded frame, so a time in a
    split manifest keeps its meaning when exclusions change.
    """
    return _clock_ms((i, frame.agent_id, frame.obs.tick_ms) for i, frame in enumerate(frames))


def _clock_ms(ordered: Iterable[tuple[int, int, int]]) -> dict[int, int]:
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
                        cut_by_gap=seg.cut_by_gap and run_i + 1 == len(runs),
                    ),
                    bucket,
                )
            )
        next_seg_idx_by_key[seg.key] = base_idx + len(runs)
    return out


def file_sha256(path: Path | str) -> str:
    """Return the lowercase hex SHA-256 digest of a file, read in chunks."""
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        while chunk := stream.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


@dataclass(frozen=True, slots=True)
class SplitStretch:
    """One half-open `[start_sec, end_sec)` time stretch on a recording's shared clock."""

    recording: str
    start_sec: float
    end_sec: float

    def __post_init__(self) -> None:
        if not isinstance(self.recording, str) or not self.recording.strip():
            raise ValueError(
                f"SplitStretch.recording must be a non-empty string, got {self.recording!r}"
            )
        if (
            isinstance(self.start_sec, bool)
            or isinstance(self.end_sec, bool)
            or not math.isfinite(self.start_sec)
            or not math.isfinite(self.end_sec)
        ):
            raise ValueError(
                "SplitStretch bounds must be finite numbers, "
                f"got {self.start_sec!r}..{self.end_sec!r}"
            )
        if self.start_sec < 0.0 or self.end_sec <= self.start_sec:
            raise ValueError(
                "SplitStretch requires 0 <= start_sec < end_sec, "
                f"got {self.start_sec}..{self.end_sec}"
            )

    @property
    def start_ms(self) -> int:
        return round(self.start_sec * 1000.0)

    @property
    def end_ms(self) -> int:
        return round(self.end_sec * 1000.0)

    def to_dict(self) -> dict[str, Any]:
        return {
            "recording": self.recording,
            "start_sec": float(self.start_sec),
            "end_sec": float(self.end_sec),
        }


@dataclass(frozen=True, slots=True)
class SplitManifest:
    """Fixed split file separating epoch-selection (`select`) and held-out (`test`) stretches."""

    select: tuple[SplitStretch, ...]
    test: tuple[SplitStretch, ...]
    version: int = SPLIT_MANIFEST_VERSION

    def to_dict(self) -> dict[str, Any]:
        return {
            "version": int(self.version),
            "select": [s.to_dict() for s in self.select],
            "test": [s.to_dict() for s in self.test],
        }


def read_split_manifest(path: Path | str) -> SplitManifest:
    """Read and validate a JSON split manifest with explicit `select` and `test` stretch lists."""
    p = Path(path)
    raw = json.loads(p.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise ValueError(f"Split manifest {p} must be a JSON object")
    ver = raw.get("version")
    if isinstance(ver, bool) or ver != SPLIT_MANIFEST_VERSION:
        raise ValueError(
            f"Unsupported split manifest version in {p}: "
            f"expected {SPLIT_MANIFEST_VERSION}, got {ver!r}"
        )
    if "select" not in raw or "test" not in raw:
        raise ValueError(f"Split manifest {p} must contain both 'select' and 'test' lists")

    def _parse_list(name: str) -> tuple[SplitStretch, ...]:
        items = raw.get(name)
        if not isinstance(items, list):
            raise ValueError(f"Split manifest {p} field {name!r} must be a JSON list")
        parsed: list[SplitStretch] = []
        for idx, item in enumerate(items):
            if not isinstance(item, dict):
                raise ValueError(f"Split manifest {p} {name}[{idx}] must be an object")
            rec = item.get("recording")
            start_s = item.get("start_sec")
            end_s = item.get("end_sec")
            if not isinstance(start_s, (int, float)) or not isinstance(end_s, (int, float)):
                raise ValueError(
                    f"Split manifest {p} {name}[{idx}] requires numeric start_sec and end_sec"
                )
            parsed.append(
                SplitStretch(
                    recording=str(rec) if isinstance(rec, str) else "",
                    start_sec=float(start_s),
                    end_sec=float(end_s),
                )
            )
        return tuple(parsed)

    return SplitManifest(select=_parse_list("select"), test=_parse_list("test"), version=int(ver))


def _recording_matches_path(spec: str, candidate: Path) -> bool:
    norm_spec = spec.strip().replace("\\", "/").strip("/")
    if not norm_spec:
        return False
    norm_cand = str(candidate).replace("\\", "/")
    norm_resolved = str(candidate.resolve()).replace("\\", "/")
    if norm_spec in (norm_cand, norm_resolved):
        return True
    spec_parts = tuple(p for p in norm_spec.split("/") if p)
    cand_parts = tuple(p for p in norm_resolved.split("/") if p)
    if len(spec_parts) == 1:
        token = spec_parts[0]
        return token == candidate.name or token in cand_parts
    return len(cand_parts) >= len(spec_parts) and cand_parts[-len(spec_parts) :] == spec_parts


def resolve_split_manifest_recordings(
    manifest: SplitManifest,
    resolved_paths: Sequence[Path],
) -> tuple[dict[int, list[SplitStretch]], dict[int, list[SplitStretch]]]:
    """Map each manifest stretch to its unique recording index and refuse overlaps."""
    select_by_file: dict[int, list[SplitStretch]] = defaultdict(list)
    test_by_file: dict[int, list[SplitStretch]] = defaultdict(list)

    def _assign(
        stretches: Sequence[SplitStretch],
        target: dict[int, list[SplitStretch]],
        list_name: str,
    ) -> None:
        for stretch in stretches:
            matches = [
                i
                for i, p in enumerate(resolved_paths)
                if _recording_matches_path(stretch.recording, p)
            ]
            if not matches:
                raise ValueError(
                    f"Split manifest {list_name} stretch recording {stretch.recording!r} "
                    "does not exist in the provided recordings"
                )
            if len(matches) > 1:
                raise ValueError(
                    f"Split manifest {list_name} stretch recording {stretch.recording!r} "
                    f"matched {len(matches)} recordings; use a more specific folder/path"
                )
            target[matches[0]].append(stretch)

    _assign(manifest.select, select_by_file, "select")
    _assign(manifest.test, test_by_file, "test")

    def _overlaps(a: SplitStretch, b: SplitStretch) -> bool:
        return a.start_ms < b.end_ms and b.start_ms < a.end_ms

    all_file_idxs = sorted(set(select_by_file) | set(test_by_file))
    for fidx in all_file_idxs:
        sel = select_by_file.get(fidx, [])
        tst = test_by_file.get(fidx, [])
        fname = str(resolved_paths[fidx])
        for a in sel:
            for b in tst:
                if _overlaps(a, b):
                    raise ValueError(
                        f"Split manifest overlaps between 'select' ({a.start_sec}..{a.end_sec}s) "
                        f"and 'test' ({b.start_sec}..{b.end_sec}s) on {fname}"
                    )
        for label, group in (("select", sel), ("test", tst)):
            ordered = sorted(group, key=lambda s: (s.start_ms, s.end_ms))
            for prev, cur in zip(ordered, ordered[1:], strict=False):
                if _overlaps(prev, cur):
                    raise ValueError(
                        f"Split manifest has overlapping stretches in {label!r} "
                        f"({prev.start_sec}..{prev.end_sec}s and "
                        f"{cur.start_sec}..{cur.end_sec}s) on {fname}"
                    )

    return dict(select_by_file), dict(test_by_file)


def recording_fight_intervals_ms(frames: Sequence[TrajectoryFrame]) -> list[tuple[int, int]]:
    """Return sorted `(start_ms, end_ms)` fight intervals on the recording's shared clock.

    Takes every recorded frame, because neither an exclusion nor lost frames in the middle of a
    fight make two independent fights of it.

    Uses the same `_FIGHT_GAP_MS` (5 s) combat-continuity rule and attacking living NPC definition
    as `summarize_recording_training_value`.
    """
    shared_ms = _recording_clock_ms(frames)
    combat_ms_set = {
        shared_ms[i]
        for i, frame in enumerate(frames)
        if any(
            actor.is_hitting_me or actor.hitting_group_member is not None
            for actor in _living_npcs_by_spawn_id(frame).values()
        )
    }
    if not combat_ms_set:
        return []

    ordered_ms = sorted(combat_ms_set)
    intervals: list[tuple[int, int]] = []
    start_ms = prev_ms = ordered_ms[0]
    for cur_ms in ordered_ms[1:]:
        if cur_ms - prev_ms > _FIGHT_GAP_MS:
            intervals.append((start_ms, prev_ms))
            start_ms = cur_ms
        prev_ms = cur_ms
    intervals.append((start_ms, prev_ms))
    return intervals


def partition_segments_by_split_stretches(
    segments: Sequence[EpisodeSegment],
    *,
    frames: Sequence[TrajectoryFrame],
    select_stretches: Sequence[SplitStretch],
    test_stretches: Sequence[SplitStretch],
    source: str,
) -> tuple[list[EpisodeSegment], list[EpisodeSegment], list[EpisodeSegment]]:
    """Partition one recording's segments into `(train, select, test)` without cutting fights.

    `frames` are all frames of the recording, before exclusions: stretch times and fights count
    from them, never from what the exclusions left. Refuses any stretch that contains zero kept
    frames, ends after the recording, or starts/ends inside an active fight interval. Slices cut
    at a stretch boundary receive `truncated=True`, `terminated=False`, and
    `started_after_cut=True` on the following slice so recurrent state resets cleanly and no
    held-out frame can enter a training window's warm-up prefix.
    """
    non_empty = [seg for seg in segments if seg.frames]
    if not select_stretches and not test_stretches:
        return (list(non_empty), [], [])

    shared_ms = _recording_clock_ms(frames)
    kept_clk = [shared_ms[i] for seg in non_empty for i in seg.frame_indices]
    last_ms = max(shared_ms.values(), default=0)
    fights_ms = recording_fight_intervals_ms(frames)

    def _validate_stretch(stretch: SplitStretch, role: str) -> None:
        s_ms, e_ms = stretch.start_ms, stretch.end_ms
        if not any(s_ms <= clk < e_ms for clk in kept_clk):
            raise ValueError(
                f"Split manifest {role!r} stretch {stretch.recording!r} "
                f"[{stretch.start_sec}..{stretch.end_sec}s) matches zero kept frames in {source}"
            )
        if e_ms > last_ms + _SPLIT_END_TOLERANCE_MS:
            raise ValueError(
                f"Split manifest {role!r} stretch {stretch.recording!r} "
                f"[{stretch.start_sec}..{stretch.end_sec}s) ends after the recording, "
                f"whose last frame is at {last_ms / 1000.0:.1f}s in {source}"
            )
        for f_start, f_end in fights_ms:
            if (f_start < s_ms <= f_end) or (f_start < e_ms <= f_end):
                raise ValueError(
                    f"Split manifest {role!r} stretch {stretch.recording!r} "
                    f"[{stretch.start_sec}..{stretch.end_sec}s) cuts fight "
                    f"[{f_start / 1000.0:.1f}..{f_end / 1000.0:.1f}s] in two on {source}"
                )

    for st in select_stretches:
        _validate_stretch(st, "select")
    for st in test_stretches:
        _validate_stretch(st, "test")

    def _role_for_ms(clk_ms: int) -> str:
        for st in test_stretches:
            if st.start_ms <= clk_ms < st.end_ms:
                return "test"
        for st in select_stretches:
            if st.start_ms <= clk_ms < st.end_ms:
                return "select"
        return "train"

    train_out: list[EpisodeSegment] = []
    select_out: list[EpisodeSegment] = []
    test_out: list[EpisodeSegment] = []
    next_seg_idx_by_key: dict[EpisodeKey, int] = {}

    for seg in non_empty:
        runs: list[tuple[str, list[TrajectoryFrame], list[int]]] = []
        for frame, f_idx in zip(seg.frames, seg.frame_indices, strict=True):
            role = _role_for_ms(shared_ms[f_idx])
            if not runs or runs[-1][0] != role:
                runs.append((role, [frame], [f_idx]))
            else:
                runs[-1][1].append(frame)
                runs[-1][2].append(f_idx)

        base_idx = next_seg_idx_by_key.get(seg.key, 0)
        for run_i, (role, run_frames, run_indices) in enumerate(runs):
            cut_at_end = (run_i + 1 < len(runs)) or seg.cut_by_exclusion
            started_after_cut = (run_i > 0) or seg.started_after_cut
            if cut_at_end:
                truncated = True
                terminated = False
            else:
                truncated = seg.truncated
                terminated = seg.terminated
            out_seg = EpisodeSegment(
                key=seg.key,
                segment_index=base_idx + run_i,
                frames=tuple(run_frames),
                frame_indices=tuple(run_indices),
                truncated=truncated,
                terminated=terminated,
                cut_by_exclusion=cut_at_end,
                started_after_cut=started_after_cut,
                cut_by_gap=seg.cut_by_gap and run_i + 1 == len(runs),
            )
            if role == "train":
                train_out.append(out_seg)
            elif role == "select":
                select_out.append(out_seg)
            else:
                test_out.append(out_seg)
        next_seg_idx_by_key[seg.key] = base_idx + len(runs)

    return train_out, select_out, test_out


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


def _diagnostic_groups(
    frames: Sequence[TrajectoryFrame],
    frame_indices: Sequence[int] | None,
    gap_offsets: tuple[int, ...],
) -> dict[int, dict[tuple[int, int, int], list[tuple[int, TrajectoryFrame]]]]:
    """Compare ticks only within a slot, session, episode and uninterrupted span."""
    if frame_indices is not None and len(frame_indices) != len(frames):
        raise ValueError(
            f"frame_indices length ({len(frame_indices)}) must match frames length ({len(frames)})"
        )
    indices = frame_indices if frame_indices is not None else range(len(frames))

    by_slot_ep: dict[int, dict[tuple[int, int, int], list[tuple[int, TrajectoryFrame]]]] = (
        defaultdict(lambda: defaultdict(list))
    )
    for file_idx, frame in zip(indices, frames, strict=True):
        key = (frame.session_id, frame.episode_id, bisect_right(gap_offsets, file_idx))
        by_slot_ep[frame.agent_id][key].append((int(file_idx), frame))
    return by_slot_ep


def check_recording_stuck_safety(
    frames: Sequence[TrajectoryFrame],
    *,
    source: str = "",
    frame_indices: Sequence[int] | None = None,
    gap_offsets: tuple[int, ...] = (),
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
    by_slot_ep = _diagnostic_groups(frames, frame_indices, gap_offsets)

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
    gap_offsets: tuple[int, ...] = (),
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
    by_slot_ep = _diagnostic_groups(frames, frame_indices, gap_offsets)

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


@dataclass(frozen=True, slots=True)
class CharacterTrainingValue:
    """Per-character training-value summary for one `(agent_id, session_id)` in a recording."""

    slot: int
    session_id: int
    roles: tuple[str, ...]
    frames: int
    fights_with_4plus_attackers: int
    seconds_with_4plus_attackers: float
    choices_while_being_hit: int
    choices_while_being_hit_with_calm_nearby: int
    choices_while_being_hit_low_hp: int
    choices_while_being_hit_calm_and_low_hp: int
    choices_among_several: int
    target_switches: int
    assists: int
    taunts: int
    retreat_sec: float
    deaths: int

    def to_dict(self) -> dict[str, Any]:
        out = asdict(self)
        out["roles"] = list(self.roles)
        return out


@dataclass(frozen=True, slots=True)
class FileTrainingValue:
    """File-level training-value summary (attackers deduplicated by `spawn_id`, not by slot)."""

    is_group: bool
    fights_with_4plus_attackers: int
    seconds_with_4plus_attackers: float
    choices_while_being_hit: int
    choices_while_being_hit_with_calm_nearby: int
    choices_while_being_hit_low_hp: int
    choices_while_being_hit_calm_and_low_hp: int
    choices_among_several: int
    target_switches: int
    assists: int
    taunts: int
    retreat_sec: float
    deaths: int
    lost_frames: int | None

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(frozen=True, slots=True)
class RecordingTrainingValue:
    """Combined file-level and per-character training-value summary for one `.eqtraj` file."""

    file: FileTrainingValue
    by_character: tuple[CharacterTrainingValue, ...]

    def to_dict(self) -> dict[str, Any]:
        return {
            "file": self.file.to_dict(),
            "by_character": [c.to_dict() for c in self.by_character],
        }


def _living_npcs_by_spawn_id(frame: TrajectoryFrame) -> dict[int, ActorObs]:
    """Return deduplicated living NPCs in `obs.nearby` and `obs.target`, keyed by `spawn_id`."""
    obs = frame.obs
    living: dict[int, ActorObs] = {}
    for actor in obs.nearby:
        if (
            actor.kind == "Npc"
            and actor.posture != "Dead"
            and (actor.hp_pct is None or actor.hp_pct > 0)
        ):
            living[actor.spawn_id] = actor
    if obs.target is not None:
        tgt = obs.target
        if tgt.kind == "Npc" and tgt.posture != "Dead" and (tgt.hp_pct is None or tgt.hp_pct > 0):
            living[tgt.spawn_id] = tgt
    return living


def _is_retreat_frame(
    frame: TrajectoryFrame,
    camp_anchors: Sequence[tuple[float, float, float]],
) -> bool:
    """Return True when `frame` reflects a camp retreat (`Phase::Escape`).

    In `apps/ma-headless/src/run/camp.rs::Phase::goal`, `Phase::Escape` sets
    `GoalDirective::MoveTo { stop_radius: 3.0 }` toward `plan.escape` (distinct from any
    `HoldCamp` anchor), whereas `Phase::WalkOut` uses `stop_radius: 5.0` and `Phase::Return`
    targets the `HoldCamp` anchor (even while a returning puller holds a vetoed attacker).
    """
    goal = frame.obs.goal
    if goal.kind != "MoveTo":
        return False
    if (
        goal.stop_radius is None
        or abs(goal.stop_radius - _RETREAT_STOP_RADIUS) > 1e-3
        or goal.x is None
        or goal.y is None
        or goal.z is None
    ):
        return False
    return not any(
        math.hypot(goal.x - cx, goal.y - cy) <= 0.5 and abs(goal.z - cz) <= 0.5
        for cx, cy, cz in camp_anchors
    )


def summarize_recording_training_value(
    segments: Sequence[EpisodeSegment],
    *,
    lost_frames: int | None = None,
    gap_offsets: tuple[int, ...] = (),
) -> RecordingTrainingValue:
    """Summarize whether a recording holds high-value combat, target-choice, and retreat data.

    Counts attacking creatures by `spawn_id` (not by slot). In group recordings, file-level
    4+-attacker fights, seconds at 4+ attackers, and retreat seconds are computed on the shared
    file clock across slots so concurrent party members are never double- or triple-counted.
    In solo recordings, each character's independent timeline is summed into the file total.
    """
    non_empty = [seg for seg in segments if seg.frames]
    all_frames = [frame for seg in non_empty for frame in seg.frames]
    is_group = recording_has_group(all_frames)

    by_char_segs: dict[SessionKey, list[EpisodeSegment]] = defaultdict(list)
    for seg in non_empty:
        by_char_segs[(seg.key[0], seg.key[1])].append(seg)

    camp_anchors_by_char: dict[SessionKey, list[tuple[float, float, float]]] = {}
    for skey, segs in by_char_segs.items():
        anchors: list[tuple[float, float, float]] = []
        for seg in segs:
            for frame in seg.frames:
                g = frame.obs.goal
                if g.kind == "HoldCamp" and g.x is not None and g.y is not None and g.z is not None:
                    pt = (float(g.x), float(g.y), float(g.z))
                    if not any(
                        math.hypot(pt[0] - ax, pt[1] - ay) <= 0.5 and abs(pt[2] - az) <= 0.5
                        for ax, ay, az in anchors
                    ):
                        anchors.append(pt)
        camp_anchors_by_char[skey] = anchors

    char_reports: list[CharacterTrainingValue] = []
    retreat_by_fidx: dict[int, bool] = {}
    attackers_by_fidx: dict[int, set[int]] = {}

    for skey in sorted(by_char_segs.keys()):
        segs = sorted(by_char_segs[skey], key=lambda s: (s.key[2], s.segment_index))
        anchors = camp_anchors_by_char[skey]
        roles_seen: set[str] = set()
        total_frames = 0
        fights_4plus = 0
        sec_4plus = 0.0
        choices_hit = 0
        choices_hit_calm = 0
        choices_hit_low_hp = 0
        choices_hit_calm_low_hp = 0
        choices_multi = 0
        switches = 0
        assists = 0
        taunts = 0
        retreat_sec = 0.0
        deaths = 0

        in_fight = False
        fight_peak = 0
        last_combat_ms: int | None = None
        last_admission: int | None = None
        last_zone: str | None = None

        char_items = sorted(
            (f_idx, frame)
            for seg in segs
            for f_idx, frame in zip(seg.frame_indices, seg.frames, strict=True)
        )
        prev_frame: TrajectoryFrame | None = None
        prev_span = 0
        for f_idx, frame in char_items:
            total_frames += 1
            obs = frame.obs
            if obs.goal.role is not None:
                roles_seen.add(obs.goal.role)

            span = bisect_right(gap_offsets, f_idx)
            dt = _tick_duration_sec(prev_frame if span == prev_span else None, frame)
            if in_fight and (
                span != prev_span
                or (last_admission is not None and obs.admission_id != last_admission)
                or (last_zone is not None and obs.zone != last_zone)
                or (last_combat_ms is not None and obs.tick_ms < last_combat_ms)
            ):
                if fight_peak >= _LARGE_FIGHT_MIN_ATTACKERS:
                    fights_4plus += 1
                in_fight = False
                fight_peak = 0
                last_combat_ms = None

            prev_span = span
            living = _living_npcs_by_spawn_id(frame)
            atk_ids = {
                sid
                for sid, actor in living.items()
                if actor.is_hitting_me or actor.hitting_group_member is not None
            }
            attackers_by_fidx[f_idx] = atk_ids

            if atk_ids:
                gap_exceeded = (
                    last_combat_ms is not None and (obs.tick_ms - last_combat_ms) > _FIGHT_GAP_MS
                )
                if not in_fight or gap_exceeded:
                    if in_fight and fight_peak >= _LARGE_FIGHT_MIN_ATTACKERS:
                        fights_4plus += 1
                    in_fight = True
                    fight_peak = len(atk_ids)
                else:
                    fight_peak = max(fight_peak, len(atk_ids))
                if len(atk_ids) >= _LARGE_FIGHT_MIN_ATTACKERS:
                    sec_4plus += dt
                last_combat_ms = obs.tick_ms
                last_admission = obs.admission_id
                last_zone = obs.zone

            in_retreat = _is_retreat_frame(frame, anchors)
            retreat_by_fidx[f_idx] = in_retreat
            if in_retreat:
                retreat_sec += dt

            deaths += sum(1 for ev in obs.events if ev.kind == "SelfDied")

            if not frame.fallback_tick:
                tgt_act = frame.intent.combat.target
                if tgt_act is not None:
                    if tgt_act.kind == "Assist":
                        assists += 1
                        switches += 1
                    elif tgt_act.kind == "Select":
                        cur_tgt = obs.target
                        same_tgt = cur_tgt is not None and (
                            cur_tgt.spawn_id,
                            cur_tgt.revision,
                        ) == (tgt_act.spawn_id, tgt_act.revision)
                        if not same_tgt:
                            switches += 1
                            n_permitted = sum(
                                1
                                for actor in living.values()
                                if actor.attackable and actor.goal_authorized
                            )
                            if n_permitted >= 2:
                                choices_multi += 1
                            if any(actor.is_hitting_me for actor in living.values()):
                                choices_hit += 1
                                has_calm = any(
                                    actor.attackable
                                    and not actor.is_hitting_me
                                    and actor.hitting_group_member is None
                                    and actor.distance <= _CALM_NEARBY_RADIUS
                                    for actor in living.values()
                                )
                                low_hp = obs.self_state.hp_pct <= _LOW_HP_PCT_THRESHOLD
                                if has_calm:
                                    choices_hit_calm += 1
                                if low_hp:
                                    choices_hit_low_hp += 1
                                if has_calm and low_hp:
                                    choices_hit_calm_low_hp += 1
                if frame.intent.combat.ability == "Taunt":
                    taunts += 1

            prev_frame = frame

        if in_fight and fight_peak >= _LARGE_FIGHT_MIN_ATTACKERS:
            fights_4plus += 1

        char_reports.append(
            CharacterTrainingValue(
                slot=skey[0],
                session_id=skey[1],
                roles=tuple(sorted(roles_seen)),
                frames=total_frames,
                fights_with_4plus_attackers=fights_4plus,
                seconds_with_4plus_attackers=round(sec_4plus, 1),
                choices_while_being_hit=choices_hit,
                choices_while_being_hit_with_calm_nearby=choices_hit_calm,
                choices_while_being_hit_low_hp=choices_hit_low_hp,
                choices_while_being_hit_calm_and_low_hp=choices_hit_calm_low_hp,
                choices_among_several=choices_multi,
                target_switches=switches,
                assists=assists,
                taunts=taunts,
                retreat_sec=round(retreat_sec, 1),
                deaths=deaths,
            )
        )

    if is_group and non_empty:
        shared_ms = _shared_file_clock_ms(non_empty)
        bucket_attackers: dict[tuple[int, int], set[int]] = defaultdict(set)
        bucket_retreat: set[tuple[int, int]] = set()
        for f_idx, clk_ms in shared_ms.items():
            bucket_key = (bisect_right(gap_offsets, f_idx), round(clk_ms / 100.0))
            atk = attackers_by_fidx.get(f_idx)
            if atk:
                bucket_attackers[bucket_key].update(atk)
            if retreat_by_fidx.get(f_idx, False):
                bucket_retreat.add(bucket_key)

        file_fights_4plus = 0
        file_sec_4plus = 0.0
        in_fight = False
        fight_peak = 0
        last_combat_bucket: int | None = None
        gap_buckets = _FIGHT_GAP_MS // 100

        prev_span = 0
        for (span, bucket), attackers in sorted(bucket_attackers.items()):
            n_atk = len(attackers)
            if n_atk <= 0:
                continue
            if (
                not in_fight
                or span != prev_span
                or (last_combat_bucket is not None and (bucket - last_combat_bucket) > gap_buckets)
            ):
                if in_fight and fight_peak >= _LARGE_FIGHT_MIN_ATTACKERS:
                    file_fights_4plus += 1
                in_fight = True
                fight_peak = n_atk
            else:
                fight_peak = max(fight_peak, n_atk)
            if n_atk >= _LARGE_FIGHT_MIN_ATTACKERS:
                file_sec_4plus += 0.1
            last_combat_bucket = bucket
            prev_span = span
        if in_fight and fight_peak >= _LARGE_FIGHT_MIN_ATTACKERS:
            file_fights_4plus += 1

        file_retreat_sec = round(len(bucket_retreat) * 0.1, 1)
        file_sec_4plus = round(file_sec_4plus, 1)
    else:
        file_fights_4plus = sum(c.fights_with_4plus_attackers for c in char_reports)
        file_sec_4plus = round(sum(c.seconds_with_4plus_attackers for c in char_reports), 1)
        file_retreat_sec = round(sum(c.retreat_sec for c in char_reports), 1)

    file_summary = FileTrainingValue(
        is_group=is_group,
        fights_with_4plus_attackers=file_fights_4plus,
        seconds_with_4plus_attackers=file_sec_4plus,
        choices_while_being_hit=sum(c.choices_while_being_hit for c in char_reports),
        choices_while_being_hit_with_calm_nearby=sum(
            c.choices_while_being_hit_with_calm_nearby for c in char_reports
        ),
        choices_while_being_hit_low_hp=sum(c.choices_while_being_hit_low_hp for c in char_reports),
        choices_while_being_hit_calm_and_low_hp=sum(
            c.choices_while_being_hit_calm_and_low_hp for c in char_reports
        ),
        choices_among_several=sum(c.choices_among_several for c in char_reports),
        target_switches=sum(c.target_switches for c in char_reports),
        assists=sum(c.assists for c in char_reports),
        taunts=sum(c.taunts for c in char_reports),
        retreat_sec=file_retreat_sec,
        deaths=sum(c.deaths for c in char_reports),
        lost_frames=lost_frames,
    )
    return RecordingTrainingValue(file=file_summary, by_character=tuple(char_reports))


@dataclass(frozen=True, slots=True)
class FlickerBand:
    """Three-band flicker check: fine <= `fine_up_to`, too much > `too_much_above`, else noticed."""

    fine_up_to: float
    too_much_above: float

    def evaluate(self, rate_per_hour: float) -> FlickerVerdict:
        if rate_per_hour <= self.fine_up_to:
            return "fine"
        if rate_per_hour > self.too_much_above:
            return "too_much"
        return "noticed"

    def to_dict(self) -> dict[str, float]:
        return {
            "fine_up_to": round(self.fine_up_to, 2),
            "too_much_above": round(self.too_much_above, 2),
        }


@dataclass(frozen=True, slots=True)
class RoleFlickerBars:
    """Per-kind flicker bands for one role slice (`all`, `main_tank`, or `helpers`)."""

    attack: FlickerBand
    movement: FlickerBand
    target: FlickerBand | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "attack": self.attack.to_dict(),
            "movement": self.movement.to_dict(),
            "target": None if self.target is None else self.target.to_dict(),
        }


@dataclass(frozen=True, slots=True)
class FlickerBaselineMetric:
    """Mean and highest single-run flicker rate across baseline rule runs."""

    mean_per_hour: float
    max_single_run_per_hour: float
    max_run_name: str | None = None

    @property
    def twice_mean_per_hour(self) -> float:
        return 2.0 * self.mean_per_hour

    def to_dict(self) -> dict[str, Any]:
        return {
            "mean_per_hour": round(self.mean_per_hour, 2),
            "max_single_run_per_hour": round(self.max_single_run_per_hour, 2),
            "twice_mean_per_hour": round(self.twice_mean_per_hour, 2),
            "max_run_name": self.max_run_name,
        }


@dataclass(frozen=True, slots=True)
class RoleFlickerBaseline:
    """Baseline rule-run flicker stats per kind for one role slice."""

    attack: FlickerBaselineMetric
    target: FlickerBaselineMetric
    movement: FlickerBaselineMetric
    total: FlickerBaselineMetric

    def to_dict(self) -> dict[str, Any]:
        return {
            "attack": self.attack.to_dict(),
            "target": self.target.to_dict(),
            "movement": self.movement.to_dict(),
            "total": self.total.to_dict(),
        }


@dataclass(frozen=True, slots=True)
class FlickerBaselineSummary:
    """Baseline mean and highest single-run flicker rates across a set of rule runs."""

    runs: int
    all: RoleFlickerBaseline
    main_tank: RoleFlickerBaseline
    helpers: RoleFlickerBaseline

    def to_dict(self) -> dict[str, Any]:
        return {
            "runs": self.runs,
            "all": self.all.to_dict(),
            "main_tank": self.main_tank.to_dict(),
            "helpers": self.helpers.to_dict(),
        }


@dataclass(frozen=True, slots=True)
class FlickerQualityBars:
    """Flicker bars per character-hour by role plus single-run per-character spike cap."""

    all: RoleFlickerBars
    main_tank: RoleFlickerBars
    helpers: RoleFlickerBars
    max_total_per_hour: float | None = None
    max_char_kind_count: int | None = FLICKER_SINGLE_RUN_MAX_CHAR_KIND_COUNT
    max_spike_runs_noticed: int = 1

    @classmethod
    def from_baseline(
        cls,
        baseline: FlickerBaselineSummary,
        *,
        target: FlickerBand,
        max_total_per_hour: float | None = None,
        max_char_kind_count: int | None = None,
    ) -> FlickerQualityBars:
        """Build flicker bars from baseline rule runs (fine <= max run, too much > 2x mean)."""

        def _role_bars(rb: RoleFlickerBaseline) -> RoleFlickerBars:
            return RoleFlickerBars(
                attack=FlickerBand(
                    fine_up_to=rb.attack.max_single_run_per_hour,
                    too_much_above=rb.attack.twice_mean_per_hour,
                ),
                movement=FlickerBand(
                    fine_up_to=rb.movement.max_single_run_per_hour,
                    too_much_above=rb.movement.twice_mean_per_hour,
                ),
                target=target,
            )

        return cls(
            all=_role_bars(baseline.all),
            main_tank=_role_bars(baseline.main_tank),
            helpers=_role_bars(baseline.helpers),
            max_total_per_hour=max_total_per_hour,
            max_char_kind_count=max_char_kind_count,
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "all": self.all.to_dict(),
            "main_tank": self.main_tank.to_dict(),
            "helpers": self.helpers.to_dict(),
            "max_total_per_hour": (
                None if self.max_total_per_hour is None else round(self.max_total_per_hour, 2)
            ),
            "max_char_kind_count": self.max_char_kind_count,
            "max_spike_runs_noticed": self.max_spike_runs_noticed,
        }


# Fixed design bars per character's alive-playing hour (same for best-guess and sampled copies).
# "Too much" makes a copy worse only if inspecting the film confirms it.
DEFAULT_FLICKER_QUALITY_BARS = FlickerQualityBars(
    all=RoleFlickerBars(
        attack=FlickerBand(fine_up_to=6.0, too_much_above=20.0),
        movement=FlickerBand(fine_up_to=12.0, too_much_above=40.0),
        target=None,
    ),
    main_tank=RoleFlickerBars(
        attack=FlickerBand(fine_up_to=6.0, too_much_above=20.0),
        movement=FlickerBand(fine_up_to=12.0, too_much_above=40.0),
        target=FlickerBand(fine_up_to=3.0, too_much_above=8.0),
    ),
    helpers=RoleFlickerBars(
        attack=FlickerBand(fine_up_to=6.0, too_much_above=20.0),
        movement=FlickerBand(fine_up_to=12.0, too_much_above=40.0),
        target=FlickerBand(fine_up_to=2.0, too_much_above=6.0),
    ),
    max_total_per_hour=None,
    max_char_kind_count=FLICKER_SINGLE_RUN_MAX_CHAR_KIND_COUNT,
    max_spike_runs_noticed=1,
)


@dataclass(frozen=True, slots=True)
class SlotFlickerStats:
    """Flicker counts and alive-playing rates within `window_ms` for one character slot."""

    slot: int
    frames: int
    duration_sec: float
    attack: int = 0
    target: int = 0
    movement: int = 0
    roles: tuple[str, ...] = ()
    playing_frames: int = 0
    playing_sec: float = 0.0
    attack_pauses: int = 0
    movement_pauses: int = 0

    @property
    def total(self) -> int:
        return self.attack + self.target + self.movement

    @property
    def uncounted_pauses(self) -> int:
        return self.attack_pauses + self.movement_pauses

    @property
    def dead_or_return_sec(self) -> float:
        return max(0.0, self.duration_sec - self.playing_sec)

    @property
    def attack_per_hour(self) -> float:
        return (self.attack * 3600.0 / self.playing_sec) if self.playing_sec > 0.0 else 0.0

    @property
    def target_per_hour(self) -> float:
        return (self.target * 3600.0 / self.playing_sec) if self.playing_sec > 0.0 else 0.0

    @property
    def movement_per_hour(self) -> float:
        return (self.movement * 3600.0 / self.playing_sec) if self.playing_sec > 0.0 else 0.0

    @property
    def total_per_hour(self) -> float:
        return (self.total * 3600.0 / self.playing_sec) if self.playing_sec > 0.0 else 0.0

    def to_dict(self) -> dict[str, Any]:
        return {
            "slot": self.slot,
            "roles": list(self.roles),
            "frames": self.frames,
            "playing_frames": self.playing_frames,
            "duration_sec": round(self.duration_sec, 1),
            "playing_sec": round(self.playing_sec, 1),
            "dead_or_return_sec": round(self.dead_or_return_sec, 1),
            "attack": self.attack,
            "target": self.target,
            "movement": self.movement,
            "total": self.total,
            "attack_pauses": self.attack_pauses,
            "movement_pauses": self.movement_pauses,
            "uncounted_pauses": self.uncounted_pauses,
            "attack_per_hour": round(self.attack_per_hour, 2),
            "target_per_hour": round(self.target_per_hour, 2),
            "movement_per_hour": round(self.movement_per_hour, 2),
            "total_per_hour": round(self.total_per_hour, 2),
        }


@dataclass(frozen=True, slots=True)
class RoleFlickerStats:
    """Flicker counts and combined alive-playing rates for one role slice."""

    slots: tuple[int, ...] = ()
    frames: int = 0
    playing_frames: int = 0
    duration_sec: float = 0.0
    playing_sec: float = 0.0
    attack: int = 0
    target: int = 0
    movement: int = 0
    attack_pauses: int = 0
    movement_pauses: int = 0

    @property
    def total(self) -> int:
        return self.attack + self.target + self.movement

    @property
    def uncounted_pauses(self) -> int:
        return self.attack_pauses + self.movement_pauses

    @property
    def dead_or_return_sec(self) -> float:
        return max(0.0, self.duration_sec - self.playing_sec)

    def _per_hour(self, count: int) -> float:
        return count * 3600.0 / self.playing_sec if self.playing_sec > 0.0 else 0.0

    @property
    def attack_per_hour(self) -> float:
        return self._per_hour(self.attack)

    @property
    def target_per_hour(self) -> float:
        return self._per_hour(self.target)

    @property
    def movement_per_hour(self) -> float:
        return self._per_hour(self.movement)

    @property
    def total_per_hour(self) -> float:
        return self._per_hour(self.total)

    def to_dict(self) -> dict[str, Any]:
        return {
            "slots": list(self.slots),
            "frames": self.frames,
            "playing_frames": self.playing_frames,
            "duration_sec": round(self.duration_sec, 1),
            "playing_sec": round(self.playing_sec, 1),
            "dead_or_return_sec": round(self.dead_or_return_sec, 1),
            "attack": self.attack,
            "target": self.target,
            "movement": self.movement,
            "total": self.total,
            "attack_pauses": self.attack_pauses,
            "movement_pauses": self.movement_pauses,
            "uncounted_pauses": self.uncounted_pauses,
            "attack_per_hour": round(self.attack_per_hour, 2),
            "target_per_hour": round(self.target_per_hour, 2),
            "movement_per_hour": round(self.movement_per_hour, 2),
            "total_per_hour": round(self.total_per_hour, 2),
        }


def _aggregate_role_flicker(slots: Sequence[SlotFlickerStats]) -> RoleFlickerStats:
    """All counts of these slots over all their alive-playing hours.

    Adding up each slot's own rate would let one flicker of a character that played for a minute
    weigh as much as sixty in an hour.
    """
    return RoleFlickerStats(
        slots=tuple(c.slot for c in slots),
        frames=sum(c.frames for c in slots),
        playing_frames=sum(c.playing_frames for c in slots),
        duration_sec=sum(c.duration_sec for c in slots),
        playing_sec=sum(c.playing_sec for c in slots),
        attack=sum(c.attack for c in slots),
        target=sum(c.target for c in slots),
        movement=sum(c.movement for c in slots),
        attack_pauses=sum(c.attack_pauses for c in slots),
        movement_pauses=sum(c.movement_pauses for c in slots),
    )


@dataclass(frozen=True, slots=True)
class RecordingFlickerSummary:
    """Per-character, per-role, and total flicker counts for a played recording."""

    window_ms: int
    attack: int
    target: int
    movement: int
    total: int
    by_character: tuple[SlotFlickerStats, ...]
    all: RoleFlickerStats = RoleFlickerStats()
    main_tank: RoleFlickerStats = RoleFlickerStats()
    helpers: RoleFlickerStats = RoleFlickerStats()
    attack_pauses: int = 0
    movement_pauses: int = 0
    bars: FlickerQualityBars | None = None
    bars_verdict: dict[str, Any] | None = None

    @property
    def uncounted_pauses(self) -> int:
        return self.attack_pauses + self.movement_pauses

    def to_dict(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "window_ms": self.window_ms,
            "attack": self.attack,
            "target": self.target,
            "movement": self.movement,
            "total": self.total,
            "attack_pauses": self.attack_pauses,
            "movement_pauses": self.movement_pauses,
            "uncounted_pauses": self.uncounted_pauses,
            "all": self.all.to_dict(),
            "main_tank": self.main_tank.to_dict(),
            "helpers": self.helpers.to_dict(),
            "by_character": [c.to_dict() for c in self.by_character],
        }
        if self.bars is not None:
            out["bars"] = self.bars.to_dict()
        if self.bars_verdict is not None:
            out["bars_verdict"] = self.bars_verdict
        return out


def evaluate_flicker_bars(
    summary: RecordingFlickerSummary,
    bars: FlickerQualityBars,
) -> dict[str, Any]:
    """Evaluate a recording's flicker summary against per-role bars and single-run character cap.

    `"too_much"` is a review flag paired with looking at the film, not a standalone failure.
    """
    rank = {"fine": 0, "noticed": 1, "too_much": 2}
    noticed: list[str] = []
    too_much: list[str] = []
    char_spikes: list[str] = []
    # Nothing measured is no pass.
    worst: FlickerVerdict | None = None

    def _record(label: str, verdict: FlickerVerdict) -> FlickerVerdict:
        nonlocal worst
        if worst is None or rank[verdict] > rank[worst]:
            worst = verdict
        if verdict == "noticed":
            noticed.append(label)
        elif verdict == "too_much":
            too_much.append(label)
        return verdict

    def _eval_role(
        role_name: str, stats: RoleFlickerStats, rbars: RoleFlickerBars
    ) -> dict[str, FlickerVerdict | None] | None:
        if not stats.slots or stats.playing_sec <= 0.0:
            return None
        out: dict[str, FlickerVerdict | None] = {
            "attack": _record(f"{role_name}:attack", rbars.attack.evaluate(stats.attack_per_hour)),
            "movement": _record(
                f"{role_name}:movement", rbars.movement.evaluate(stats.movement_per_hour)
            ),
            "target": (
                None
                if rbars.target is None
                else _record(f"{role_name}:target", rbars.target.evaluate(stats.target_per_hour))
            ),
        }
        return out

    all_v = _eval_role("all", summary.all, bars.all)
    tank_v = _eval_role("main_tank", summary.main_tank, bars.main_tank)
    helpers_v = _eval_role("helpers", summary.helpers, bars.helpers)
    total_cap_v: FlickerVerdict | None = None
    if bars.max_total_per_hour is not None and summary.all.playing_sec > 0.0:
        total_cap_v = "too_much" if summary.all.total_per_hour > bars.max_total_per_hour else "fine"
        _record("all:total_cap", total_cap_v)

    if bars.max_char_kind_count is not None:
        cap = bars.max_char_kind_count
        for ch in summary.by_character:
            if ch.playing_sec <= 0.0:
                continue
            for kind_name, cnt in (
                ("attack", ch.attack),
                ("target", ch.target),
                ("movement", ch.movement),
            ):
                if cnt > cap:
                    tag = f"slot{ch.slot}:{kind_name}({cnt}>{cap})"
                    char_spikes.append(tag)
                    _record(tag, "noticed")

    return {
        "worst": worst,
        "noticed": noticed,
        "too_much": too_much,
        "char_spikes": char_spikes,
        "total_cap": total_cap_v,
        "all": all_v,
        "main_tank": tank_v,
        "helpers": helpers_v,
        "uncounted_pauses": summary.uncounted_pauses,
        "attack_pauses": summary.attack_pauses,
        "movement_pauses": summary.movement_pauses,
    }


def evaluate_flicker_run_set(
    summaries: Sequence[RecordingFlickerSummary],
    bars: FlickerQualityBars = DEFAULT_FLICKER_QUALITY_BARS,
    *,
    run_names: Sequence[str] | None = None,
) -> dict[str, Any]:
    """Evaluate a multi-run set (e.g. 12 runs) on mean per-char-hour rates and spike runs."""
    baseline = summarize_flicker_baseline(summaries, run_names=run_names)
    names = (
        list(run_names) if run_names is not None else [f"run_{i}" for i in range(len(summaries))]
    )
    rank = {"fine": 0, "noticed": 1, "too_much": 2}
    noticed: list[str] = []
    too_much: list[str] = []
    worst: FlickerVerdict | None = None

    def _record(label: str, verdict: FlickerVerdict) -> FlickerVerdict:
        nonlocal worst
        if worst is None or rank[verdict] > rank[worst]:
            worst = verdict
        if verdict == "noticed":
            noticed.append(label)
        elif verdict == "too_much":
            too_much.append(label)
        return verdict

    def _eval_mean_role(
        role_name: str, rb: RoleFlickerBaseline, rbars: RoleFlickerBars, active: bool
    ) -> dict[str, FlickerVerdict | None] | None:
        if not active:
            return None
        return {
            "attack": _record(
                f"{role_name}:attack", rbars.attack.evaluate(rb.attack.mean_per_hour)
            ),
            "movement": _record(
                f"{role_name}:movement", rbars.movement.evaluate(rb.movement.mean_per_hour)
            ),
            "target": (
                None
                if rbars.target is None
                else _record(f"{role_name}:target", rbars.target.evaluate(rb.target.mean_per_hour))
            ),
        }

    all_active = any(s.all.playing_sec > 0.0 for s in summaries)
    tank_active = any(s.main_tank.playing_sec > 0.0 for s in summaries)
    helpers_active = any(s.helpers.playing_sec > 0.0 for s in summaries)
    all_v = _eval_mean_role("all", baseline.all, bars.all, all_active)
    tank_v = _eval_mean_role("main_tank", baseline.main_tank, bars.main_tank, tank_active)
    helpers_v = _eval_mean_role("helpers", baseline.helpers, bars.helpers, helpers_active)

    spike_runs: list[str] = []
    if bars.max_char_kind_count is not None:
        cap = bars.max_char_kind_count
        for s, name in zip(summaries, names, strict=True):
            hits = [
                f"slot{c.slot}:{k}={cnt}"
                for c in s.by_character
                for k, cnt in (("atk", c.attack), ("tgt", c.target), ("mov", c.movement))
                if cnt > cap
            ]
            if hits:
                spike_runs.append(f"{name}({','.join(hits)})")
        if len(spike_runs) > bars.max_spike_runs_noticed:
            _record(f"single_run_spikes({len(spike_runs)})", "too_much")
        elif spike_runs:
            _record(f"single_run_spikes({len(spike_runs)})", "noticed")

    return {
        "worst": worst,
        "noticed": noticed,
        "too_much": too_much,
        "spike_runs": spike_runs,
        "all": all_v,
        "main_tank": tank_v,
        "helpers": helpers_v,
        "uncounted_pauses": sum(s.uncounted_pauses for s in summaries),
        "attack_pauses": sum(s.attack_pauses for s in summaries),
        "movement_pauses": sum(s.movement_pauses for s in summaries),
    }


def summarize_flicker_baseline(
    summaries: Sequence[RecordingFlickerSummary],
    *,
    run_names: Sequence[str] | None = None,
) -> FlickerBaselineSummary:
    """Compute mean and highest single-run flicker rates per kind and per role across runs."""
    if not summaries:
        raise ValueError("summaries must be non-empty")
    if run_names is not None and len(run_names) != len(summaries):
        raise ValueError(
            f"run_names length ({len(run_names)}) must match summaries ({len(summaries)})"
        )
    names = list(run_names) if run_names is not None else [None] * len(summaries)

    def _metric(values: list[tuple[float, str | None]]) -> FlickerBaselineMetric:
        if not values:
            return FlickerBaselineMetric(0.0, 0.0, None)
        mean_v = sum(v for v, _ in values) / len(values)
        max_v, max_name = max(values, key=lambda pair: pair[0])
        return FlickerBaselineMetric(
            mean_per_hour=mean_v,
            max_single_run_per_hour=max_v,
            max_run_name=max_name,
        )

    def _role_baseline(role_attr: str) -> RoleFlickerBaseline:
        active = [
            (getattr(s, role_attr), name)
            for s, name in zip(summaries, names, strict=True)
            if getattr(s, role_attr).playing_sec > 0.0
        ]
        return RoleFlickerBaseline(
            attack=_metric([(r.attack_per_hour, n) for r, n in active]),
            target=_metric([(r.target_per_hour, n) for r, n in active]),
            movement=_metric([(r.movement_per_hour, n) for r, n in active]),
            total=_metric([(r.total_per_hour, n) for r, n in active]),
        )

    return FlickerBaselineSummary(
        runs=len(summaries),
        all=_role_baseline("all"),
        main_tank=_role_baseline("main_tank"),
        helpers=_role_baseline("helpers"),
    )


@dataclass(slots=True)
class _Changes:
    """One kind of choice: its state, the policy's last change of it, and the changes undone."""

    window_ms: int
    # What a pause looks like: not attacking, standing. Nothing else may pass for one.
    rest: Any = _UNKNOWN
    state: Any = _UNKNOWN
    last: tuple[Any, int] | None = None
    undone: int = 0
    pauses: int = 0
    # Pending at-most-1-tick pause: `(pre_state, pre_last, paused_val, pause_tick_ms)`.
    pending_pause: tuple[Any, tuple[Any, int] | None, Any, int] | None = None

    def forget(self) -> None:
        self.state, self.last, self.pending_pause = _UNKNOWN, None, None

    def _commit_pause(self) -> None:
        if self.pending_pause is None:
            return
        pre_state, pre_last, paused_val, pause_ms = self.pending_pause
        self.pending_pause = None
        self.state, self.last = pre_state, pre_last
        self.choose(paused_val, pause_ms)

    def follow(self, seen: Any) -> None:
        """Take over what the game shows. A difference here wasn't the policy's change."""
        if self.pending_pause is not None:
            return
        if seen != self.state:
            self.state, self.last = seen, None

    def resolve_pause(self, new: Any, *, seen: Any = _UNKNOWN) -> bool:
        """Resolve a pending 1-tick pause on the next tick.

        Returns True when the policy immediately resumed `pre_state` (recording an uncounted
        1-tick pause and restoring `(pre_state, pre_last)`). Otherwise commits the deferred
        change so pauses longer than one tick count normally.
        """
        if self.pending_pause is None:
            return False
        pre_state, pre_last, _, _ = self.pending_pause
        if new is not _UNKNOWN and new == pre_state:
            self.pauses += 1
            self.state, self.last, self.pending_pause = pre_state, pre_last, None
            return True
        self._commit_pause()
        if seen is not _UNKNOWN and seen != self.state:
            self.state, self.last = seen, None
        return False

    def choose(self, new: Any, tick_ms: int, *, allow_pause: bool = False) -> None:
        """Take the policy's choice, and count it when it undoes its own last change in time."""
        if self.pending_pause is not None and self.resolve_pause(new):
            return
        if self.state is _UNKNOWN:
            self.state = new
        elif new != self.state:
            if allow_pause and new == self.rest:
                self.pending_pause = (self.state, self.last, new, tick_ms)
                return
            if (
                self.last is not None
                and new == self.last[0]
                and 0 < tick_ms - self.last[1] <= self.window_ms
            ):
                self.undone += 1
            self.last, self.state = (self.state, tick_ms), new


def _measure_segment_flickers(
    frames: Sequence[TrajectoryFrame],
    *,
    playing_flags: Sequence[bool] | None = None,
    window_ms: int = FLICKER_WINDOW_MS,
) -> tuple[int, int, int, int, int, int, float, float]:
    """Count policy-owned flickers, uncounted 1-tick pauses, and alive-playing time in a segment.

    Only the policy's own changes count: `old -> new`, and its very next change goes back to `old`
    within `window_ms`. A tick's observation already shows what the tick before sent, so a target or
    attack state that differs was ended by the game (the target died) or its command was refused.
    Losing the target also starts movement afresh: stopping at a corpse and following the next
    opponent is an ordinary kill. Ticks with `stunned` are left out (keeping the state from before
    the stun). A pause of at most one tick that directly follows a change of target or the end of a
    stun and then goes on with the same thing is recorded as an uncounted pause (preserving the
    pre-pause state); anything longer counts as flicker, and so does one tick of attacking or moving
    between two of rest. Ticks without an answer in time (`fallback_tick`) hold no choice of
    movement, but they make a pause longer than one tick. Non-playing ticks (dead, unconscious, or
    post-death walk-back), `SelfDied` / `SelfRespawned` / `ZoneChanged`, and jumps in time start
    everything afresh.
    """
    if playing_flags is not None and len(playing_flags) != len(frames):
        raise ValueError(
            f"playing_flags length ({len(playing_flags)}) must match frames ({len(frames)})"
        )

    attack, target = _Changes(window_ms, rest=False), _Changes(window_ms)
    movement = _Changes(window_ms, rest="Idle")
    prev_frame: TrajectoryFrame | None = None
    prev_tick_ms: int | None = None
    prev_target: int | None = None
    prev_ask: str | None = None
    assisting = False
    was_stunned = False
    playing_frames = 0
    duration_sec = 0.0
    playing_sec = 0.0

    def _reset_all() -> None:
        nonlocal prev_target, prev_ask, assisting, was_stunned
        for changes in (attack, target, movement):
            changes.forget()
        prev_target, prev_ask, assisting, was_stunned = None, None, False, False

    for idx, frame in enumerate(frames):
        dt = _tick_duration_sec(prev_frame, frame)
        prev_frame = frame
        duration_sec += dt

        obs, combat = frame.obs, frame.intent.combat
        tick_ms = int(obs.tick_ms)
        is_playing = True if playing_flags is None else bool(playing_flags[idx])
        if not is_playing:
            _reset_all()
            prev_tick_ms = tick_ms
            continue

        playing_frames += 1
        playing_sec += dt

        if any(ev.kind in _JUMP_EVENT_KINDS for ev in obs.events) or (
            prev_tick_ms is not None
            and (tick_ms < prev_tick_ms or tick_ms - prev_tick_ms > _MAX_CONTIGUOUS_TICK_MS)
        ):
            _reset_all()
        prev_tick_ms = tick_ms

        if obs.self_state.stunned:
            # Leave out stunned ticks without resetting state; nothing can be chosen while stunned.
            was_stunned = True
            continue

        just_left_stun = was_stunned
        was_stunned = False

        seen = None if obs.target is None else int(obs.target.spawn_id)
        target_lost = seen is None and prev_target is not None and prev_ask != "Clear"
        if target_lost:
            movement.forget()

        target_changed = False
        if assisting and seen is not None and seen != target.state:
            # The server's answer to the policy's assist, which takes longer than a tick.
            target.choose(seen, tick_ms)
            target_changed = True
            assisting = False
        target.follow(seen)

        ask = combat.target
        if ask is not None and ask.kind == "Select" and ask.spawn_id is not None:
            new_tgt = int(ask.spawn_id)
            if new_tgt != target.state:
                target_changed = True
            target.choose(new_tgt, tick_ms)
            assisting = False
        elif ask is not None and ask.kind == "Clear":
            if target.state is not None:
                target_changed = True
            target.choose(None, tick_ms)
            assisting = False
        elif ask is not None and ask.kind == "Assist":
            assisting = True

        allow_pause = target_changed or (just_left_stun and not target_lost)
        seen_atk = bool(obs.self_state.auto_attack_on)
        cmd_atk = None if combat.auto_attack is None else bool(combat.auto_attack)

        # Attack: resolve any pending 1-tick pause, handle post-stun obs drop, then apply choice.
        if attack.pending_pause is not None:
            atk_cand = _UNKNOWN if cmd_atk is None else cmd_atk
            if not attack.resolve_pause(atk_cand, seen=seen_atk) and cmd_atk is not None:
                attack.choose(cmd_atk, tick_ms, allow_pause=allow_pause)
        elif just_left_stun and not target_lost and attack.state is not _UNKNOWN:
            if cmd_atk is not None:
                if cmd_atk != attack.state:
                    attack.choose(cmd_atk, tick_ms, allow_pause=True)
            elif seen_atk != attack.state:
                # Stun dropped auto-attack and the policy did not resume on tick 1 -> 1-tick pause.
                attack.choose(seen_atk, tick_ms, allow_pause=True)
        else:
            attack.follow(seen_atk)
            if cmd_atk is not None:
                attack.choose(cmd_atk, tick_ms, allow_pause=allow_pause)

        # Movement: fallback ticks hold no choice; otherwise resolve pending pause & apply choice.
        if frame.fallback_tick:
            movement._commit_pause()
        else:
            loco_kind = str(frame.intent.locomotion.kind)
            if movement.pending_pause is not None:
                if not movement.resolve_pause(loco_kind):
                    movement.choose(loco_kind, tick_ms, allow_pause=allow_pause)
            else:
                movement.choose(loco_kind, tick_ms, allow_pause=allow_pause)
        prev_target, prev_ask = seen, None if ask is None else ask.kind

    return (
        attack.undone,
        target.undone,
        movement.undone,
        attack.pauses,
        movement.pauses,
        playing_frames,
        duration_sec,
        playing_sec,
    )


def _count_segment_flickers(
    frames: Sequence[TrajectoryFrame],
    *,
    window_ms: int = FLICKER_WINDOW_MS,
) -> tuple[int, int, int]:
    """Count attack, target, and movement changes taken back within `window_ms` in one segment."""
    atk, tgt, mov, _, _, _, _, _ = _measure_segment_flickers(frames, window_ms=window_ms)
    return atk, tgt, mov


def summarize_recording_flicker(
    segments: Sequence[EpisodeSegment],
    *,
    window_ms: int = FLICKER_WINDOW_MS,
    raw_frames: Sequence[TrajectoryFrame] | None = None,
    gap_offsets: Sequence[int] = (),
    bars: FlickerQualityBars | None = None,
) -> RecordingFlickerSummary:
    """Summarize alive-playing flicker counts and rates per character slot and per role."""
    if window_ms <= 0:
        raise ValueError(f"window_ms must be positive, got {window_ms}")

    from eq_agent_trainer.bc_grading import compute_post_death_return_flags

    pdr_by_fidx: dict[int, bool] | None = None
    if raw_frames is not None:
        raw_pdr = compute_post_death_return_flags(raw_frames, gap_offsets)
        pdr_by_fidx = {i: raw_pdr[i] for i in range(len(raw_pdr))}
    else:
        ordered = sorted(
            (f_idx, frame)
            for seg in segments
            for f_idx, frame in zip(seg.frame_indices, seg.frames, strict=True)
        )
        if ordered:
            ord_pdr = compute_post_death_return_flags([f for _, f in ordered], gap_offsets)
            pdr_by_fidx = {f_idx: flag for (f_idx, _), flag in zip(ordered, ord_pdr, strict=True)}

    by_slot: dict[int, dict[str, Any]] = {}
    for seg in segments:
        if not seg.frames:
            continue
        slot = int(seg.key[0])
        if pdr_by_fidx is not None and len(seg.frame_indices) == len(seg.frames):
            playing_flags = [
                (not pdr_by_fidx.get(f_idx, False)) and (not frame.obs.self_state.unconscious)
                for f_idx, frame in zip(seg.frame_indices, seg.frames, strict=True)
            ]
        else:
            seg_pdr = compute_post_death_return_flags(seg.frames)
            playing_flags = [
                (not is_pdr) and (not frame.obs.self_state.unconscious)
                for is_pdr, frame in zip(seg_pdr, seg.frames, strict=True)
            ]

        atk_f, tgt_f, mov_f, atk_p, mov_p, play_n, dur_s, play_s = _measure_segment_flickers(
            seg.frames,
            playing_flags=playing_flags,
            window_ms=window_ms,
        )
        acc = by_slot.setdefault(
            slot,
            {
                "frames": 0,
                "playing_frames": 0,
                "duration_sec": 0.0,
                "playing_sec": 0.0,
                "attack": 0,
                "target": 0,
                "movement": 0,
                "attack_pauses": 0,
                "movement_pauses": 0,
                "roles": set(),
            },
        )
        acc["frames"] += len(seg.frames)
        acc["playing_frames"] += play_n
        acc["duration_sec"] += dur_s
        acc["playing_sec"] += play_s
        acc["attack"] += atk_f
        acc["target"] += tgt_f
        acc["movement"] += mov_f
        acc["attack_pauses"] += atk_p
        acc["movement_pauses"] += mov_p
        for frame in seg.frames:
            if frame.obs.goal.role is not None:
                acc["roles"].add(frame.obs.goal.role)

    chars = tuple(
        SlotFlickerStats(
            slot=slot,
            roles=tuple(sorted(acc["roles"])),
            frames=int(acc["frames"]),
            playing_frames=int(acc["playing_frames"]),
            duration_sec=float(acc["duration_sec"]),
            playing_sec=float(acc["playing_sec"]),
            attack=int(acc["attack"]),
            target=int(acc["target"]),
            movement=int(acc["movement"]),
            attack_pauses=int(acc["attack_pauses"]),
            movement_pauses=int(acc["movement_pauses"]),
        )
        for slot, acc in sorted(by_slot.items())
    )
    tank_slots = [c for c in chars if "MainTank" in c.roles]
    helper_slots = [c for c in chars if "MainTank" not in c.roles]
    all_stats = _aggregate_role_flicker(chars)
    tank_stats = _aggregate_role_flicker(tank_slots)
    helper_stats = _aggregate_role_flicker(helper_slots)

    summary = RecordingFlickerSummary(
        window_ms=window_ms,
        attack=all_stats.attack,
        target=all_stats.target,
        movement=all_stats.movement,
        total=all_stats.total,
        by_character=chars,
        all=all_stats,
        main_tank=tank_stats,
        helpers=helper_stats,
        attack_pauses=all_stats.attack_pauses,
        movement_pauses=all_stats.movement_pauses,
        bars=bars,
    )
    if bars is not None:
        return RecordingFlickerSummary(
            window_ms=summary.window_ms,
            attack=summary.attack,
            target=summary.target,
            movement=summary.movement,
            total=summary.total,
            by_character=summary.by_character,
            all=summary.all,
            main_tank=summary.main_tank,
            helpers=summary.helpers,
            attack_pauses=summary.attack_pauses,
            movement_pauses=summary.movement_pauses,
            bars=bars,
            bars_verdict=evaluate_flicker_bars(summary, bars),
        )
    return summary


def format_inspection_report(report: dict[str, Any]) -> str:
    """Format one `inspect_recording` dict as a compact, human-readable text report."""
    tv = report["training_value"]
    fsum = tv["file"]
    chars = tv["by_character"]
    kind = "group" if fsum["is_group"] else "solo"
    rev = report.get("observation_revision")
    spoken = report.get("group_lines_spoken")
    clean = "clean" if report["clean"] else f"unclean ({report.get('integrity_reason')})"
    lost = fsum["lost_frames"]
    lost_str = "unknown" if lost is None else str(lost)
    label = report.get("path") or report["file"]

    lines = [
        f"=== {label} ({kind}, rev={rev}, {clean}) ===",
        (
            f"  Frames: kept={report['frames_kept']}/{report['frames_total']} "
            f"(excluded={report['frames_excluded']}, lost={lost_str}, "
            f"group_lines_spoken={spoken})"
        ),
        (
            f"  4+ attackers: {fsum['fights_with_4plus_attackers']} fight(s), "
            f"{fsum['seconds_with_4plus_attackers']:.1f}s"
        ),
        (
            f"  Choices while hit: {fsum['choices_while_being_hit']} "
            f"(calm<=60: {fsum['choices_while_being_hit_with_calm_nearby']}, "
            f"hp<=40%: {fsum['choices_while_being_hit_low_hp']}, "
            f"calm&hp<=40%: {fsum['choices_while_being_hit_calm_and_low_hp']})"
        ),
        (
            f"  Actions: choice_multi={fsum['choices_among_several']}, "
            f"switches={fsum['target_switches']}, "
            f"assist={fsum['assists']}, taunt={fsum['taunts']}"
        ),
        f"  Retreat: {fsum['retreat_sec']:.1f}s | Deaths: {fsum['deaths']} | Lost: {lost_str}",
    ]
    flicker = report.get("flicker")
    if isinstance(flicker, dict):
        all_flk = flicker.get("all")
        rate_suffix = ""
        if isinstance(all_flk, dict) and all_flk.get("playing_sec", 0.0) > 0.0:
            rate_suffix = (
                f" | {all_flk['total_per_hour']:.1f}/playing-hr "
                f"(atk={all_flk['attack_per_hour']:.1f}/hr, "
                f"tgt={all_flk['target_per_hour']:.1f}/hr, "
                f"mov={all_flk['movement_per_hour']:.1f}/hr; "
                f"dead/walk-back left out={all_flk['dead_or_return_sec']:.1f}s)"
            )
        lines.append(
            f"  Flicker (<={flicker['window_ms']}ms): total={flicker['total']} "
            f"(attack={flicker['attack']}, target={flicker['target']}, "
            f"movement={flicker['movement']}){rate_suffix}"
        )
        for role_label, role_key in (("main_tank", "main_tank"), ("helpers", "helpers")):
            rf = flicker.get(role_key)
            if isinstance(rf, dict) and rf.get("slots"):
                lines.append(
                    f"    {role_label:10s} slots={rf['slots']} "
                    f"playing={rf['playing_sec']:.1f}s: "
                    f"tot={rf['total']} ({rf['total_per_hour']:.1f}/hr) | "
                    f"atk={rf['attack']} ({rf['attack_per_hour']:.1f}/hr) "
                    f"tgt={rf['target']} ({rf['target_per_hour']:.1f}/hr) "
                    f"mov={rf['movement']} ({rf['movement_per_hour']:.1f}/hr)"
                )
        verdict = flicker.get("bars_verdict")
        uncounted = int(flicker.get("uncounted_pauses", 0))
        atk_p = int(flicker.get("attack_pauses", 0))
        mov_p = int(flicker.get("movement_pauses", 0))
        pause_note = f" (uncounted 1-tick pauses: {uncounted} [atk={atk_p}, mov={mov_p}])"
        if not isinstance(verdict, dict):
            lines.append(f"    Flicker bars: no bar set{pause_note}")
        elif verdict["worst"] is None:
            lines.append(f"    Flicker bars: not measurable (nobody played){pause_note}")
        else:
            too_much = verdict.get("too_much") or []
            noticed = verdict.get("noticed") or []
            if too_much:
                parts = [f"too much (check film): {', '.join(too_much)}"]
                if noticed:
                    parts.append(f"noticed: {', '.join(noticed)}")
                lines.append(f"    Flicker bars: {'; '.join(parts)}{pause_note}")
            elif noticed:
                lines.append(f"    Flicker bars: noticed: {', '.join(noticed)}{pause_note}")
            else:
                lines.append(f"    Flicker bars: all fine{pause_note}")
    flicker_by_slot: dict[int, dict[str, Any]] = {}
    if isinstance(flicker, dict):
        for fc in flicker.get("by_character", ()):
            flicker_by_slot[int(fc["slot"])] = fc
    if chars:
        lines.append("  Per character:")
        for c in chars:
            roles_str = ",".join(c["roles"]) if c["roles"] else "-"
            fc = flicker_by_slot.get(int(c["slot"]))
            flk_str = (
                f" | flicker={fc['total']}(atk={fc['attack']},tgt={fc['target']},"
                f"mov={fc['movement']},{fc['total_per_hour']:.1f}/hr)"
                if fc is not None
                else ""
            )
            lines.append(
                f"    slot {c['slot']} ({roles_str}, {c['frames']}f): "
                f"4+={c['fights_with_4plus_attackers']}f/"
                f"{c['seconds_with_4plus_attackers']:.1f}s | "
                f"hit_choice={c['choices_while_being_hit']}"
                f"(calm={c['choices_while_being_hit_with_calm_nearby']},"
                f"hp40={c['choices_while_being_hit_low_hp']},"
                f"both={c['choices_while_being_hit_calm_and_low_hp']}) | "
                f"multi={c['choices_among_several']} sw={c['target_switches']} "
                f"ast={c['assists']} tnt={c['taunts']} | "
                f"retreat={c['retreat_sec']:.1f}s deaths={c['deaths']}{flk_str}"
            )
    warnings: list[str] = []
    warnings.extend(report.get("velocity_warnings", ()))
    warnings.extend(report.get("self_velocity_consistency", {}).get("warnings", ()))
    warnings.extend(report.get("stuck_after_exclusions", {}).get("warnings", ()))
    if warnings:
        lines.append(f"  Warnings ({len(warnings)}):")
        for w in warnings:
            lines.append(f"    - {w}")
    return "\n".join(lines)


def inspect_recording(
    eqtraj_path: Path | str,
    *,
    flicker_bars: FlickerQualityBars | None = DEFAULT_FLICKER_QUALITY_BARS,
) -> dict[str, Any]:
    """Run integrity, revision, exclusion, velocity, stuck, and training-value checks."""
    given_path = str(eqtraj_path)
    path = Path(eqtraj_path)
    res = read_eqtraj_checked(path)
    integrity = check_recording_integrity(path, res)
    exclusions = read_recording_exclusions(path)
    gap_offsets = integrity.gap_offsets
    raw_stuck = check_recording_stuck_safety(res.frames, source=given_path, gap_offsets=gap_offsets)

    applied = apply_recording_exclusions(
        res.frames,
        exclusions,
        source=given_path,
        require_contiguous_ticks=False,
        gap_offsets=gap_offsets,
    )
    kept_frames = [f for seg in applied.segments for f in seg.frames]
    kept_indices = [i for seg in applied.segments for i in seg.frame_indices]
    vel = check_recording_velocity_sanity(kept_frames, source=given_path)
    self_vel = check_recording_self_velocity_consistency(
        kept_frames, source=given_path, frame_indices=kept_indices, gap_offsets=gap_offsets
    )
    kept_stuck = check_recording_stuck_safety(
        kept_frames, source=given_path, frame_indices=kept_indices, gap_offsets=gap_offsets
    )
    lost_frames = None if integrity.report is None else integrity.report.lost
    training_value = summarize_recording_training_value(
        applied.segments, lost_frames=lost_frames, gap_offsets=gap_offsets
    )
    flicker = summarize_recording_flicker(
        applied.segments,
        raw_frames=res.frames,
        gap_offsets=gap_offsets,
        bars=flicker_bars,
    )
    return {
        "path": given_path,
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
        "training_value": training_value.to_dict(),
        "flicker": flicker.to_dict(),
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
                "cut_by_gap": seg.cut_by_gap,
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

    A clean close requires the sidecar to exist and explain all losses,
    `error is None`, no stream truncation, `report.bytes == file_size`, and
    `report.frames == len(read_result.frames)`. Reject unverified gaps even in
    legacy mode. For an incomplete close with trustworthy boundaries or an
    older report without gaps, return a reason for dropping the final episodes.
    """
    path = Path(eqtraj_path)
    actual_bytes = path.stat().st_size
    parsed_frames = len(read_result.frames)

    try:
        report = read_recording_report(path)
    except InvalidRecordingGaps:
        raise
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
    if report.lost > 0 and not report.gaps:
        reasons.append(f"lost={report.lost}")
    if report.bytes != actual_bytes:
        reasons.append(f"bytes mismatch (report={report.bytes}, file={actual_bytes})")
    if report.frames != parsed_frames:
        reasons.append(f"frames mismatch (report={report.frames}, parsed={parsed_frames})")
    # After a write error the counts describe a prefix. A partial next frame
    # does not invalidate gaps inside that prefix.
    prefix_complete = actual_bytes >= report.bytes and parsed_frames >= report.frames
    if report.gaps and reasons and (report.error is None or not prefix_complete):
        raise InvalidRecordingGaps("Cannot verify gap offsets: " + "; ".join(reasons))
    if report.error is not None:
        reasons.append(f"error={report.error!r}")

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

    Earlier episodes still need to be split at any reported gaps.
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
            "Inspect `.eqtraj` recordings for integrity, exclusions, velocity, stuck slots, "
            "and training value."
        )
    )
    parser.add_argument("paths", nargs="+", help="One or more `.eqtraj` files to inspect.")
    parser.add_argument(
        "--format",
        choices=("text", "json"),
        default="text",
        help="Output format: compact human-readable 'text' (default) or structured 'json'.",
    )
    return parser


def main(argv: list[str] | None = None) -> None:
    """CLI entrypoint for `python -m eq_agent_trainer.dataset <file.eqtraj> ...`."""
    args = _build_inspect_parser().parse_args(argv)
    reports = [inspect_recording(p) for p in args.paths]
    if args.format == "json":
        print(json.dumps(reports[0] if len(reports) == 1 else reports, indent=2))
    else:
        print("\n\n".join(format_inspection_report(r) for r in reports))


if __name__ == "__main__":
    main()
