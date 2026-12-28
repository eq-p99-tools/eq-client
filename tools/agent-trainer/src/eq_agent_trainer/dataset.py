"""`.eqtraj` trajectory reader, writer, and episode-level dataset utilities."""

from __future__ import annotations

import io
import logging
import random
import struct
from collections import defaultdict
from collections.abc import Iterable, Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import BinaryIO

import msgpack
import zstandard as zstd

from eq_agent_trainer.constants import EQTRAJ_MAGIC, MAX_IPC_FRAME_BYTES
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
_FRAME_HEADER = struct.Struct(">I")
_ZSTD_READ_CHUNK_BYTES = 65_536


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
