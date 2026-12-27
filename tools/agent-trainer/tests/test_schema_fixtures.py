"""Schema round-trip, MessagePack wire-format, and `.eqtraj` dataset tests.

Tests synthetic Section 6 fixtures immediately and automatically validates every
golden `.msgpack` fixture in `crates/eq-client-agent/fixtures/v1/` as soon as
`#1718` lands them on `main`.
"""

from __future__ import annotations

import io
from pathlib import Path
from typing import Any

import pytest

from eq_agent_trainer.constants import EQTRAJ_MAGIC, MAX_IPC_FRAME_BYTES, OBS_SCHEMA_VERSION
from eq_agent_trainer.contract import (
    ActionBatch,
    AgentIntent,
    AgentObservation,
    CombatIntent,
    ConColorValue,
    GoalDirective,
    LocomotionIntent,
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
    read_eqtraj,
    split_episodes_by_id,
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


def test_golden_v1_fixtures_when_present() -> None:
    """Round-trip every `.msgpack` / `.eqtraj` file in `crates/eq-client-agent/fixtures/v1/`."""
    if not GOLDEN_V1_DIR.exists():
        pytest.skip("crates/eq-client-agent/fixtures/v1/ not yet merged from #1718")

    msgpack_files = sorted(GOLDEN_V1_DIR.glob("*.msgpack"))
    eqtraj_files = sorted(GOLDEN_V1_DIR.glob("*.eqtraj"))
    assert msgpack_files or eqtraj_files, "fixtures/v1/ exists but contains no golden fixtures"

    for path in msgpack_files:
        raw = decode_msgpack(path.read_bytes())
        name = path.stem.lower()
        if "tick_batch" in name or "tickbatch" in name:
            decoded = TickBatch.from_wire(raw)
        elif "action_batch" in name or "actionbatch" in name:
            decoded = ActionBatch.from_wire(raw)
        elif "intent" in name:
            decoded = AgentIntent.from_wire(raw)
        elif "frame" in name or "trajectory" in name:
            decoded = TrajectoryFrame.from_wire(raw)
        else:
            decoded = AgentObservation.from_wire(raw)
        repacked = decode_msgpack(encode_msgpack(decoded))
        assert_wire_approx(repacked, raw, rel=1e-5)

    for path in eqtraj_files:
        header, frames = read_eqtraj(path)
        assert header.schema_version == OBS_SCHEMA_VERSION
        assert len(frames) > 0
        buf = io.BytesIO()
        write_eqtraj(buf, header, frames)
        header2, frames2 = read_eqtraj(buf.getvalue())
        assert header2 == header
        assert len(frames2) == len(frames)
        for f1, f2 in zip(frames, frames2, strict=True):
            assert_wire_approx(f2.to_wire(), f1.to_wire(), rel=1e-5)


def test_make_group_obs_roundtrip_smoke() -> None:
    """Ensure group observation with all ActionOutcomeStage variants round-trips cleanly."""
    obs = make_group_obs()
    wire = decode_msgpack(encode_msgpack(obs, single_float=True))
    decoded = AgentObservation.from_wire(wire)
    assert_wire_approx(decoded.to_wire(), obs.to_wire())
