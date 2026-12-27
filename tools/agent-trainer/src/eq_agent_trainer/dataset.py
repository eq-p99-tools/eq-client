"""`.eqtraj` trajectory reader, writer, and episode-level dataset utilities."""

from __future__ import annotations

import io
import random
from collections import defaultdict
from collections.abc import Iterable, Iterator
from pathlib import Path
from typing import BinaryIO

import zstandard as zstd

from eq_agent_trainer.constants import EQTRAJ_MAGIC
from eq_agent_trainer.contract import (
    TrajectoryFileHeader,
    TrajectoryFrame,
    decode_msgpack,
    encode_msgpack,
    pack_length_prefixed,
    read_exact,
    read_length_prefixed,
)

EpisodeKey = tuple[int, int, int]  # (agent_id, session_id, episode_id)


def write_eqtraj(
    target: Path | str | BinaryIO,
    header: TrajectoryFileHeader,
    frames: Iterable[TrajectoryFrame],
    *,
    single_float: bool = False,
) -> int:
    """Write an `EQTRJ001` trajectory file (raw or zstd-compressed frames).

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


def iter_eqtraj(
    source: Path | str | BinaryIO | bytes,
) -> tuple[TrajectoryFileHeader, Iterator[TrajectoryFrame]]:
    """Open an `.eqtraj` file/buffer and return `(header, frame_iterator)`."""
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
        try:
            if header.zstd_compressed:
                dctx = zstd.ZstdDecompressor()
                with dctx.stream_reader(stream, closefd=False) as zin:
                    while True:
                        payload = read_length_prefixed(zin)
                        if payload is None:
                            break
                        yield TrajectoryFrame.from_wire(decode_msgpack(payload))
            else:
                while True:
                    payload = read_length_prefixed(stream)
                    if payload is None:
                        break
                    yield TrajectoryFrame.from_wire(decode_msgpack(payload))
        finally:
            if owns_stream:
                stream.close()

    return header, _frame_gen()


def read_eqtraj(
    source: Path | str | BinaryIO | bytes,
) -> tuple[TrajectoryFileHeader, list[TrajectoryFrame]]:
    """Read an entire `.eqtraj` file or byte buffer into memory."""
    header, it = iter_eqtraj(source)
    return header, list(it)


def group_episodes(frames: Iterable[TrajectoryFrame]) -> dict[EpisodeKey, list[TrajectoryFrame]]:
    """Group trajectory frames by `(agent_id, session_id, episode_id)` in tick order."""
    grouped: dict[EpisodeKey, list[TrajectoryFrame]] = defaultdict(list)
    for frame in frames:
        key: EpisodeKey = (frame.agent_id, frame.session_id, frame.episode_id)
        grouped[key].append(frame)
    for ep_frames in grouped.values():
        ep_frames.sort(key=lambda f: f.tick_id)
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
