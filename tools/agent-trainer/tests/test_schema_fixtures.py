"""Schema round-trip, MessagePack wire-format, and `.eqtraj` dataset tests.

Tests synthetic Section 6 fixtures immediately and automatically validates every
golden `.msgpack` fixture in `crates/eq-client-agent/fixtures/v1/` as soon as
`#1718` lands them on `main`.
"""

from __future__ import annotations

import dataclasses
import io
import json
import logging
from pathlib import Path
from typing import Any

import pytest

from eq_agent_trainer.constants import EQTRAJ_MAGIC, MAX_IPC_FRAME_BYTES, OBS_SCHEMA_VERSION
from eq_agent_trainer.contract import (
    ALL_ABILITIES_TUPLE,
    AbilityState,
    ActionBatch,
    AgentEvent,
    AgentIntent,
    AgentObservation,
    CampFilter,
    CombatIntent,
    ConColorValue,
    GoalDirective,
    LocomotionIntent,
    PendingInviteObs,
    ProtocolVersionError,
    SchemaVersionError,
    SocialAction,
    TargetAction,
    TickBatch,
    TrajectoryFileHeader,
    TrajectoryFrame,
    decode_msgpack,
    encode_msgpack,
    pack_length_prefixed,
    read_length_prefixed,
)
from eq_agent_trainer.dataset import (
    group_episodes,
    iter_eqtraj,
    read_eqtraj,
    read_eqtraj_checked,
    split_episodes_by_id,
    validate_frame_privacy,
    validate_training_header,
    write_eqtraj,
)
from tests.synthetic_fixtures import (
    make_group_obs,
    make_solo_obs,
    make_tick_and_action_batches,
    make_trajectory_frames,
)

REPO_ROOT = Path(__file__).resolve().parents[3]
GOLDEN_V1_DIR = REPO_ROOT / "crates" / "eq-client-agent" / "fixtures" / "v1"


def assert_wire_approx(actual: Any, expected: Any, *, rel: float = 1e-5) -> None:
    """Recursively compare decoded wire maps/lists with float tolerance (`rel=1e-5`)."""
    if isinstance(expected, float) or isinstance(actual, float):
        assert isinstance(actual, (int, float)) and not isinstance(actual, bool)
        assert isinstance(expected, (int, float)) and not isinstance(expected, bool)
        assert actual == pytest.approx(expected, rel=rel, abs=1e-6)
    elif isinstance(expected, dict):
        assert isinstance(actual, dict)
        assert set(actual.keys()) == set(expected.keys())
        for k in expected:
            assert_wire_approx(actual[k], expected[k], rel=rel)
    elif isinstance(expected, list):
        assert isinstance(actual, list)
        assert len(actual) == len(expected)
        for a, b in zip(actual, expected, strict=True):
            assert_wire_approx(a, b, rel=rel)
    else:
        assert type(actual) is type(expected)
        assert actual == expected


@pytest.mark.parametrize("single_float", [False, True])
def test_tick_and_action_batch_msgpack_roundtrip(single_float: bool) -> None:
    """Round-trip `TickBatch` and `ActionBatch` via named-map MessagePack with float tolerance."""
    tick_batch, action_batch = make_tick_and_action_batches()

    raw_tick = encode_msgpack(tick_batch, single_float=single_float)
    unpacked_tick = decode_msgpack(raw_tick)
    # Verify named-map structure, explicit nil optionals, and externally tagged enums.
    assert unpacked_tick["protocol_version"] == 1
    assert unpacked_tick["schema_version"] == 1
    step0_obs = unpacked_tick["steps"][0]["obs"]
    assert "pending_invite" in step0_obs and step0_obs["pending_invite"] is None
    assert "HoldCamp" in step0_obs["goal"]
    assert step0_obs["goal"]["HoldCamp"]["filter"]["max_con_color"] == "White"
    step1_obs = unpacked_tick["steps"][1]["obs"]
    assert step1_obs["self_state"]["endurance_pct"] is None
    assert step1_obs["target"]["con_color"] == {"Other": 99}

    decoded_tick = TickBatch.from_wire(unpacked_tick)
    assert_wire_approx(decoded_tick.to_wire(), tick_batch.to_wire())

    raw_act = encode_msgpack(action_batch, single_float=single_float)
    unpacked_act = decode_msgpack(raw_act)
    assert "Steer" in unpacked_act["actions"][0]["intent"]["locomotion"]
    assert unpacked_act["actions"][0]["intent"]["combat"]["target"] is None
    assert unpacked_act["actions"][0]["intent"]["combat"]["posture"] is None
    assert unpacked_act["actions"][1]["policy_version"] == 4

    decoded_act = ActionBatch.from_wire(unpacked_act)
    assert_wire_approx(decoded_act.to_wire(), action_batch.to_wire())


def test_all_goal_locomotion_social_enum_variants_roundtrip() -> None:
    """Verify every Phase 1 `GoalDirective`, `LocomotionIntent`, and `SocialAction` variant."""
    goals = [
        GoalDirective(kind="Idle"),
        GoalDirective(kind="HoldCamp", x=1.0, y=2.0, z=3.0, radius=35.0, role="MainTank"),
        GoalDirective(kind="EngageTarget", spawn_id=77, revision=2, role="Solo"),
        GoalDirective(kind="AssistMember", member_spawn_id=10, member_revision=1, role="MeleeDps"),
        GoalDirective(kind="FollowMember", member_spawn_id=10, member_revision=1, distance=15.0),
        GoalDirective(kind="Rest", target_hp_pct=90),
        GoalDirective(kind="MoveTo", x=-50.0, y=100.0, z=5.0, stop_radius=6.0),
    ]
    for g in goals:
        wire = decode_msgpack(encode_msgpack(g, single_float=True))
        if g.kind == "Idle":
            assert wire == "Idle"
        else:
            assert isinstance(wire, dict) and list(wire.keys()) == [g.kind]
        assert_wire_approx(GoalDirective.from_wire(wire).to_wire(), g.to_wire())

    locos = [
        LocomotionIntent(kind="Idle"),
        LocomotionIntent(kind="Steer", forward=1.0, strafe=-0.5, turn=0.25),
        LocomotionIntent(
            kind="StickTarget", spawn_id=5, revision=9, desired_range=11.0, behind=True
        ),
        LocomotionIntent(kind="NavigateTo", x=10.0, y=20.0, z=1.0, stop_radius=3.0),
        LocomotionIntent(kind="FaceHeading", heading=256.0),
    ]
    for loco in locos:
        wire = decode_msgpack(encode_msgpack(loco, single_float=True))
        assert_wire_approx(LocomotionIntent.from_wire(wire).to_wire(), loco.to_wire())

    socials = [
        SocialAction(kind="GroupInvite", spawn_id=4, revision=1),
        SocialAction(kind="GroupAccept", invitation_id=99),
        SocialAction(kind="GroupDecline", invitation_id=100),
        SocialAction(kind="GroupDisband"),
        SocialAction(kind="Chat", channel="Group", target=None, text=""),
    ]
    intent = AgentIntent(
        locomotion=LocomotionIntent(kind="Idle"),
        combat=CombatIntent(target=TargetAction(kind="Select", spawn_id=201, revision=3)),
        social=tuple(socials),
    )
    decoded_intent = AgentIntent.from_wire(decode_msgpack(encode_msgpack(intent)))
    assert decoded_intent == intent

    for cc in (ConColorValue("Gray"), ConColorValue("Red"), ConColorValue("Other", 42)):
        assert ConColorValue.from_wire(decode_msgpack(encode_msgpack(cc))) == cc


@pytest.mark.parametrize("zstd_compressed", [False, True])
def test_eqtraj_file_roundtrip_raw_and_zstd(tmp_path: Path, zstd_compressed: bool) -> None:
    """Write and read `.eqtraj` files with `EQTRJ001` header in raw and zstd modes."""
    header, frames = make_trajectory_frames()
    header = TrajectoryFileHeader(
        schema_version=header.schema_version,
        created_unix_ms=header.created_unix_ms,
        zstd_compressed=zstd_compressed,
        debug_text_included=header.debug_text_included,
        host_kind=header.host_kind,
    )
    out_path = tmp_path / ("sample_zstd.eqtraj" if zstd_compressed else "sample_raw.eqtraj")
    written = write_eqtraj(out_path, header, frames, single_float=True)
    assert written == len(frames)

    raw_bytes = out_path.read_bytes()
    assert raw_bytes[:8] == EQTRAJ_MAGIC

    read_header, read_frames = read_eqtraj(out_path)
    assert read_header == header
    assert len(read_frames) == len(frames)
    for actual, expected in zip(read_frames, frames, strict=True):
        assert_wire_approx(actual.to_wire(), expected.to_wire())


def test_version_and_framing_errors_fail_fast() -> None:
    """Reject bad magic, bad versions, truncated frames, and oversized payloads."""
    with pytest.raises(ValueError, match="Invalid .eqtraj magic"):
        read_eqtraj(b"BADMAGIC\x00\x00\x00\x01\x80")

    bad_obs = make_solo_obs().to_wire()
    bad_obs["schema_version"] = 99
    with pytest.raises(SchemaVersionError):
        AgentObservation.from_wire(bad_obs)

    tick_batch, action_batch = make_tick_and_action_batches()
    bad_tb = tick_batch.to_wire()
    bad_tb["protocol_version"] = 2
    with pytest.raises(ProtocolVersionError):
        TickBatch.from_wire(bad_tb)

    bad_ab = action_batch.to_wire()
    bad_ab["schema_version"] = 99
    with pytest.raises(SchemaVersionError):
        ActionBatch.from_wire(bad_ab)

    with pytest.raises(ValueError, match="MAX_IPC_FRAME_BYTES"):
        pack_length_prefixed(b"x" * (MAX_IPC_FRAME_BYTES + 1))

    # Oversized header on read
    oversized_hdr = (MAX_IPC_FRAME_BYTES + 1).to_bytes(4, "big") + b"\x00"
    with pytest.raises(ValueError, match="MAX_IPC_FRAME_BYTES"):
        read_length_prefixed(io.BytesIO(oversized_hdr))

    # Truncated body
    truncated = (10).to_bytes(4, "big") + b"abc"
    with pytest.raises(EOFError):
        read_length_prefixed(io.BytesIO(truncated))


def test_episode_grouping_and_disjoint_split() -> None:
    """Episode split keeps complete episodes intact with zero train/val leakage."""
    _, base_frames = make_trajectory_frames()
    all_frames: list[TrajectoryFrame] = []
    for ep_id in range(1, 11):
        for t in (2, 0, 1):
            base = base_frames[t]
            all_frames.append(
                TrajectoryFrame(
                    schema_version=OBS_SCHEMA_VERSION,
                    agent_id=0,
                    session_id=1001,
                    control_epoch=base.control_epoch,
                    episode_id=ep_id,
                    tick_id=t,
                    episode_reset=(t == 0),
                    recurrent_reset=(t == 0),
                    fallback_tick=False,
                    source=base.source,
                    obs=base.obs,
                    intent=base.intent,
                    extra_human_actions=base.extra_human_actions,
                    applied_steer=base.applied_steer,
                    action_outcomes=base.action_outcomes,
                )
            )

    episodes = group_episodes(all_frames)
    assert len(episodes) == 10
    for ep_frames in episodes.values():
        assert [f.tick_id for f in ep_frames] == [0, 1, 2]

    train_keys, val_keys = split_episodes_by_id(episodes, val_fraction=0.1, seed=42)
    assert len(train_keys) == 9
    assert len(val_keys) == 1
    assert set(train_keys).isdisjoint(set(val_keys))


def test_golden_v1_fixtures() -> None:
    """Round-trip every golden `.msgpack` and `.eqtraj` fixture and compare with its `.json`."""
    assert GOLDEN_V1_DIR.is_dir(), f"Missing golden fixtures directory: {GOLDEN_V1_DIR}"

    msgpack_files = sorted(GOLDEN_V1_DIR.glob("*.msgpack"))
    eqtraj_files = sorted(GOLDEN_V1_DIR.glob("*.eqtraj"))
    assert msgpack_files, "No .msgpack fixtures found in fixtures/v1/"
    assert eqtraj_files, "No .eqtraj fixtures found in fixtures/v1/"

    msgpack_decoders: dict[str, Any] = {
        "observation_solo": AgentObservation,
        "observation_group": AgentObservation,
        "intent_concurrent": AgentIntent,
        "intent_steer": AgentIntent,
        "intent_stick": AgentIntent,
        "intent_navigate": AgentIntent,
        "intent_face": AgentIntent,
        "intent_clear": AgentIntent,
        "ipc_tick_batch": TickBatch,
        "ipc_action_batch": ActionBatch,
    }

    for path in msgpack_files:
        decoder = msgpack_decoders.get(path.stem)
        if decoder is None:
            pytest.fail(f"Unknown golden .msgpack fixture filename: {path.name}")
        raw = decode_msgpack(path.read_bytes())
        decoded = decoder.from_wire(raw)
        repacked = decode_msgpack(encode_msgpack(decoded))
        assert_wire_approx(repacked, raw, rel=1e-5)

        json_mirror = path.with_suffix(".json")
        assert json_mirror.is_file(), f"Missing JSON mirror for {path.name}"
        expected_json = json.loads(json_mirror.read_text(encoding="utf-8"))
        assert_wire_approx(repacked, expected_json, rel=1e-5)

    known_eqtraj = {"trajectory_human_takeover"}
    for path in eqtraj_files:
        if path.stem not in known_eqtraj:
            pytest.fail(f"Unknown golden .eqtraj fixture filename: {path.name}")
        result = read_eqtraj_checked(path)
        assert not result.truncated
        assert result.header.schema_version == OBS_SCHEMA_VERSION
        assert len(result.frames) > 0
        validate_training_header(result.header, source=path.name)
        for frame in result.frames:
            validate_frame_privacy(frame, source=path.name)

        buf = io.BytesIO()
        write_eqtraj(buf, result.header, result.frames)
        header2, frames2 = read_eqtraj(buf.getvalue())
        assert header2 == result.header
        assert len(frames2) == len(result.frames)
        for f1, f2 in zip(result.frames, frames2, strict=True):
            assert_wire_approx(f2.to_wire(), f1.to_wire(), rel=1e-5)

        json_mirror = path.with_suffix(".json")
        assert json_mirror.is_file(), f"Missing JSON mirror for {path.name}"
        expected_json = json.loads(json_mirror.read_text(encoding="utf-8"))
        assert_wire_approx(result.header.to_wire(), expected_json["header"], rel=1e-5)
        assert len(result.frames) == len(expected_json["frames"])
        for f_rec, f_json in zip(result.frames, expected_json["frames"], strict=True):
            assert_wire_approx(f_rec.to_wire(), f_json, rel=1e-5)


def test_all_24_eq_network_abilities_roundtrip_and_nonexistent_rejected() -> None:
    """All 24 `eq_network_game::abilities::Ability::ALL` variants decode; invalid ones fail."""
    assert len(ALL_ABILITIES_TUPLE) == 24
    assert "Tracking" in ALL_ABILITIES_TUPLE

    for ability_name in ALL_ABILITIES_TUPLE:
        st = AbilityState(ability=ability_name, has_skill=True, ready=True, remaining_ms=0)
        decoded = AbilityState.from_wire(decode_msgpack(encode_msgpack(st)))
        assert decoded == st
        ci = CombatIntent(ability=ability_name)
        assert CombatIntent.from_wire(decode_msgpack(encode_msgpack(ci))) == ci

    for invalid in ("ApplyPoison", "Intimidation", "NotARealAbility"):
        with pytest.raises(ValueError, match="Invalid Ability"):
            AbilityState.from_wire(
                {"ability": invalid, "has_skill": True, "ready": True, "remaining_ms": 0}
            )


def test_truncated_eqtraj_recovers_complete_frames_raw_and_zstd(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Truncated uncompressed and zstd recordings recover all complete frames and warn."""
    base_header, base_frames = make_trajectory_frames()
    template = base_frames[0]

    # 1. Uncompressed: 100 frames cut in the middle of the last frame -> 99 recovered
    raw_frames = [
        TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=0,
            session_id=10,
            control_epoch=1,
            episode_id=1,
            tick_id=i,
            episode_reset=(i == 0),
            recurrent_reset=(i == 0),
            fallback_tick=False,
            source=template.source,
            obs=template.obs,
            intent=template.intent,
            applied_steer=template.applied_steer,
        )
        for i in range(100)
    ]
    raw_path = tmp_path / "raw_100.eqtraj"
    write_eqtraj(raw_path, base_header, raw_frames)
    raw_data = raw_path.read_bytes()
    cut_raw = raw_data[:-20]  # slice inside frame 99

    with caplog.at_level(logging.WARNING):
        res_raw = read_eqtraj_checked(cut_raw)
    assert res_raw.truncated is True
    assert res_raw.truncation_reason is not None
    assert len(res_raw.frames) == 99
    assert res_raw.frames[-1].tick_id == 98
    with pytest.raises(EOFError, match="Truncated .eqtraj"):
        read_eqtraj(cut_raw, strict=True)

    # 2. Zstd-compressed: 600 frames flushed every 50, cut at 60% -> hundreds of frames recovered
    zstd_header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=base_header.created_unix_ms,
        zstd_compressed=True,
        debug_text_included=False,
        host_kind="Headless",
    )
    zstd_frames = [
        TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=0,
            session_id=11,
            control_epoch=1,
            episode_id=1,
            tick_id=i,
            episode_reset=(i == 0),
            recurrent_reset=(i == 0),
            fallback_tick=False,
            source=template.source,
            obs=template.obs,
            intent=template.intent,
            applied_steer=template.applied_steer,
        )
        for i in range(600)
    ]
    zstd_path = tmp_path / "zstd_600.eqtraj"
    write_eqtraj(zstd_path, zstd_header, zstd_frames, zstd_flush_every=50)
    zstd_data = zstd_path.read_bytes()
    cut_zstd = zstd_data[: int(len(zstd_data) * 0.6)]

    caplog.clear()
    with caplog.at_level(logging.WARNING):
        res_zstd = read_eqtraj_checked(cut_zstd)
    assert res_zstd.truncated is True
    assert res_zstd.truncation_reason is not None
    assert len(res_zstd.frames) >= 200
    assert [f.tick_id for f in res_zstd.frames] == list(range(len(res_zstd.frames)))
    assert any("Truncated .eqtraj" in rec.message for rec in caplog.records)
    with pytest.raises(EOFError, match="Truncated .eqtraj"):
        read_eqtraj(cut_zstd, strict=True)


def test_group_episodes_rejects_duplicate_tick_id() -> None:
    """Merging frames with colliding `(agent_id, session_id, episode_id, tick_id)` fails fast."""
    _, frames = make_trajectory_frames()
    duplicate = [*frames, frames[1]]
    with pytest.raises(ValueError, match="Duplicate tick_id"):
        group_episodes(duplicate)
    with pytest.raises(ValueError, match="Duplicate tick_id"):
        group_episodes(duplicate, require_contiguous_ticks=True)


def test_group_episodes_continuity_strict_vs_diagnostic() -> None:
    """Diagnostic grouping permits `tick_id` gaps; strict training grouping rejects them."""
    _, base_frames = make_trajectory_frames()
    gapped = [
        dataclasses.replace(base_frames[0], tick_id=0),
        dataclasses.replace(base_frames[1], tick_id=1),
        dataclasses.replace(base_frames[2], tick_id=3),
    ]
    diagnostic = group_episodes(gapped)
    key = next(iter(diagnostic))
    assert [f.tick_id for f in diagnostic[key]] == [0, 1, 3]

    with pytest.raises(ValueError, match="Non-contiguous tick_id"):
        group_episodes(gapped, require_contiguous_ticks=True)


def test_training_privacy_checks_reject_sensitive_fields_without_echoing_text(
    tmp_path: Path,
) -> None:
    """Diagnostic reads stay permissive; training validators reject debug headers and raw text."""
    header, base_frames = make_trajectory_frames()
    clean_goal = dataclasses.replace(
        base_frames[0].obs.goal, camp_filter=CampFilter(allow_neutral=False)
    )
    clean_obs = dataclasses.replace(
        base_frames[0].obs,
        goal=clean_goal,
        pending_invite=PendingInviteObs(invitation_id=1, inviter=""),
    )
    clean_frame = dataclasses.replace(base_frames[0], obs=clean_obs)
    validate_training_header(header)
    validate_frame_privacy(clean_frame)

    debug_header = dataclasses.replace(header, debug_text_included=True)
    debug_path = tmp_path / "debug_capture.eqtraj"
    write_eqtraj(debug_path, debug_header, [clean_frame])
    # Diagnostic readers keep working on debug_text_included=True files.
    assert read_eqtraj_checked(debug_path).header.debug_text_included is True
    assert read_eqtraj(debug_path)[0].debug_text_included is True
    stream_hdr, stream_iter = iter_eqtraj(debug_path)
    assert stream_hdr.debug_text_included is True
    assert len(list(stream_iter)) == 1
    with pytest.raises(ValueError, match="debug_text_included"):
        validate_training_header(debug_header, source=debug_path.name)

    secret = "SENTINEL_PRIVATE_TEXT_991"
    assert clean_obs.target is not None
    bad_cases: list[tuple[str, TrajectoryFrame]] = [
        (
            "obs.target.name",
            dataclasses.replace(
                clean_frame,
                obs=dataclasses.replace(
                    clean_obs, target=dataclasses.replace(clean_obs.target, name=secret)
                ),
            ),
        ),
        (
            "obs.nearby",
            dataclasses.replace(
                clean_frame,
                obs=dataclasses.replace(
                    clean_obs,
                    nearby=(dataclasses.replace(clean_obs.nearby[0], name=secret),),
                ),
            ),
        ),
        (
            "obs.group",
            dataclasses.replace(
                clean_frame,
                obs=dataclasses.replace(
                    clean_obs,
                    group=(dataclasses.replace(make_group_obs().group[0], name=secret),),
                ),
            ),
        ),
        (
            "obs.pending_invite.inviter",
            dataclasses.replace(
                clean_frame,
                obs=dataclasses.replace(
                    clean_obs, pending_invite=PendingInviteObs(invitation_id=9, inviter=secret)
                ),
            ),
        ),
        (
            "allowed_names",
            dataclasses.replace(
                clean_frame,
                obs=dataclasses.replace(
                    clean_obs,
                    goal=dataclasses.replace(
                        clean_goal, camp_filter=CampFilter(allowed_names=(secret,))
                    ),
                ),
            ),
        ),
        (
            "excluded_names",
            dataclasses.replace(
                clean_frame,
                obs=dataclasses.replace(
                    clean_obs,
                    goal=dataclasses.replace(
                        clean_goal, camp_filter=CampFilter(excluded_names=(secret,))
                    ),
                ),
            ),
        ),
        (
            "AgentEvent::Chat",
            dataclasses.replace(
                clean_frame,
                obs=dataclasses.replace(
                    clean_obs,
                    events=(AgentEvent(kind="Chat", channel="Say", sender="", text=""),),
                ),
            ),
        ),
        (
            "AgentEvent::Chat",
            dataclasses.replace(
                clean_frame,
                obs=dataclasses.replace(
                    clean_obs,
                    events=(AgentEvent(kind="Chat", channel="Tell", sender=secret, text=secret),),
                ),
            ),
        ),
        (
            "SocialAction::Chat",
            dataclasses.replace(
                clean_frame,
                intent=dataclasses.replace(
                    clean_frame.intent,
                    social=(SocialAction(kind="Chat", channel="Group", target=None, text=""),),
                ),
            ),
        ),
        (
            "SocialAction::Chat",
            dataclasses.replace(
                clean_frame,
                intent=dataclasses.replace(
                    clean_frame.intent,
                    social=(SocialAction(kind="Chat", channel="Tell", target=secret, text=secret),),
                ),
            ),
        ),
    ]
    for expected_field, bad_frame in bad_cases:
        with pytest.raises(ValueError, match=expected_field) as exc_info:
            validate_frame_privacy(bad_frame)
        assert secret not in str(exc_info.value)


def test_read_length_prefixed_handles_short_reads_byte_by_byte() -> None:
    """A stream returning 1 byte per `.read()` still decodes 4-byte length headers cleanly."""

    class OneByteStream(io.RawIOBase):
        def __init__(self, data: bytes) -> None:
            self._data = data
            self._pos = 0

        def read(self, size: int = -1) -> bytes:
            if self._pos >= len(self._data) or size == 0:
                return b""
            out = self._data[self._pos : self._pos + 1]
            self._pos += 1
            return out

    framed = pack_length_prefixed(b"hello") + pack_length_prefixed(b"world!")
    stream = OneByteStream(framed)
    assert read_length_prefixed(stream) == b"hello"  # type: ignore[arg-type]
    assert read_length_prefixed(stream) == b"world!"  # type: ignore[arg-type]
    assert read_length_prefixed(stream) is None  # type: ignore[arg-type]


def test_concatenated_multi_frame_zstd_eqtraj_reads_all_600_frames() -> None:
    """12 concatenated zstd frames of 50 rows each yield all 600 rows with `truncated=False`."""
    import zstandard as zstd

    base_header, base_frames = make_trajectory_frames()
    template = base_frames[0]
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=base_header.created_unix_ms,
        zstd_compressed=True,
        debug_text_included=False,
        host_kind="Headless",
    )

    buf = io.BytesIO()
    buf.write(EQTRAJ_MAGIC)
    buf.write(pack_length_prefixed(encode_msgpack(header)))
    cctx = zstd.ZstdCompressor()
    tick = 0
    for _ in range(12):
        raw_chunk = bytearray()
        for _ in range(50):
            frame = TrajectoryFrame(
                schema_version=OBS_SCHEMA_VERSION,
                agent_id=0,
                session_id=77,
                control_epoch=1,
                episode_id=1,
                tick_id=tick,
                episode_reset=(tick == 0),
                recurrent_reset=(tick == 0),
                fallback_tick=False,
                source=template.source,
                obs=template.obs,
                intent=template.intent,
                applied_steer=template.applied_steer,
            )
            raw_chunk.extend(pack_length_prefixed(encode_msgpack(frame)))
            tick += 1
        # Each 50-row group is its own complete, closed zstd frame concatenated back-to-back.
        buf.write(cctx.compress(bytes(raw_chunk)))

    full_bytes = buf.getvalue()
    res = read_eqtraj_checked(full_bytes)
    assert res.truncated is False
    assert res.truncation_reason is None
    assert len(res.frames) == 600
    assert [f.tick_id for f in res.frames] == list(range(600))

    # Cutting the concatenated multi-frame file at 60% recovers all earlier complete zstd frames
    cut_res = read_eqtraj_checked(full_bytes[: int(len(full_bytes) * 0.6)])
    assert cut_res.truncated is True
    assert len(cut_res.frames) >= 300
    assert [f.tick_id for f in cut_res.frames] == list(range(len(cut_res.frames)))


def test_make_group_obs_roundtrip_smoke() -> None:
    """Ensure group observation with all ActionOutcomeStage variants round-trips cleanly."""
    obs = make_group_obs()
    wire = decode_msgpack(encode_msgpack(obs, single_float=True))
    decoded = AgentObservation.from_wire(wire)
    assert_wire_approx(decoded.to_wire(), obs.to_wire())
