"""Unit tests for recording training-value inspection (`dataset.inspect_recording` & CLI)."""

from __future__ import annotations

import dataclasses
import json
from pathlib import Path

import pytest

from eq_agent_trainer.constants import OBS_SCHEMA_VERSION, OBSERVATION_REVISION
from eq_agent_trainer.contract import (
    AgentEvent,
    AgentIntent,
    CombatIntent,
    GoalDirective,
    LocomotionIntent,
    TargetAction,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.dataset import (
    RecordingReport,
    _count_segment_flickers,
    format_inspection_report,
    inspect_recording,
    main,
    write_eqtraj,
    write_recording_report,
)
from tests.synthetic_fixtures import make_actor, make_group_obs, make_solo_obs


def _header() -> TrajectoryFileHeader:
    return TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )


def test_group_inspection_deduplicates_attackers_by_spawn_id_and_counts_all_metrics(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """Group inspection deduplicates attackers by `spawn_id`, avoids 3x retreat, and formats CLI."""
    frames: list[TrajectoryFrame] = []
    heur = TrajectorySource(kind="Heuristic")

    # Two group slots (MainTank slot 1 and MeleeDps slot 2) interleaved across 20 ticks (2.0 s).
    # Note slot 1 and slot 2 have different tick_ms launch bases (10_000 vs 50_000) AND
    # different local actor revisions for the exact same zone spawn_ids!
    # Ticks 0..9 (1.0 s): ONLY 2 distinct attacking spawn_ids (301, 302) -> must NOT count as 4+
    #   even though both slots see both mobs (2 * 2 = 4 per-slot sightings).
    # Ticks 10..14 (0.5 s): 4 distinct attacking spawn_ids (301..304) split across slot 1
    #   (301, 302, 303) and slot 2 (302, 303, 304) -> union is 4 attackers = 1 fight, 0.5 s!
    # Ticks 15..19 (0.5 s): both slots retreat (`MoveTo`, stop_radius=3.0, vetoed attacker)
    #   -> file retreat_sec must be 0.5 s (NOT 1.0 s), while each character reports 0.5 s!
    for t in range(20):
        for slot, session_id, role, base_ms, rev_off in (
            (1, 5001, "MainTank", 10_000, 0),
            (2, 5002, "MeleeDps", 50_000, 100),
        ):
            base_obs = make_group_obs(tick_ms=base_ms + t * 100)
            if t < 10:
                atk_ids = (301, 302)
            elif t < 15:
                atk_ids = (301, 302, 303) if slot == 1 else (302, 303, 304)
            else:
                atk_ids = (301,)

            actors = [
                make_actor(
                    spawn_id=sid,
                    revision=1 + rev_off,
                    pos=(12.0 + i, 22.0, 0.0),
                    distance=8.0 + i,
                    is_hitting_me=(slot == 1 and sid == 301),
                    hitting_group_member=101 if not (slot == 1 and sid == 301) else None,
                    goal_authorized=(t < 15),
                    attackable=True,
                )
                for i, sid in enumerate(atk_ids)
            ]
            # Add one calm attackable NPC 40 units away (<= 60) on tick 2 for slot 1
            if slot == 1 and t == 2:
                actors.append(
                    make_actor(
                        spawn_id=399,
                        revision=1,
                        pos=(50.0, 20.0, 0.0),
                        distance=40.0,
                        is_hitting_me=False,
                        hitting_group_member=None,
                        goal_authorized=True,
                        attackable=True,
                    )
                )

            if t < 15:
                goal = GoalDirective(
                    kind="HoldCamp",
                    x=10.0,
                    y=20.0,
                    z=0.0,
                    radius=45.0,
                    role=role,  # type: ignore[arg-type]
                )
            else:
                goal = GoalDirective(kind="MoveTo", x=200.0, y=200.0, z=0.0, stop_radius=3.0)

            hp_pct = 35 if (slot == 1 and t == 2) else 90
            cur_target = None if (slot == 1 and t in (2, 11)) else actors[0]
            events = (AgentEvent(kind="SelfDied"),) if (slot == 2 and t == 19) else ()

            obs = dataclasses.replace(
                base_obs,
                goal=goal,
                self_state=dataclasses.replace(
                    base_obs.self_state,
                    pos=(10.0, 20.0, 0.0),
                    vel=(0.0, 0.0, 0.0),
                    hp_pct=hp_pct,
                ),
                target=cur_target,
                nearby=tuple(actors),
                events=events,
            )

            target_act: TargetAction | None = None
            ability: str | None = None
            if slot == 1 and t == 2:
                # Choice while hit, calm mob 40 units away, 35% HP (<=40%), among >=2 permitted
                target_act = TargetAction(kind="Select", spawn_id=301, revision=1)
            elif slot == 1 and t == 11:
                # Choice while being hit, NO calm mob nearby, at 90% HP, among >=2 permitted
                target_act = TargetAction(kind="Select", spawn_id=302, revision=1)
            elif slot == 1 and t == 5:
                ability = "Taunt"
            elif slot == 2 and t == 4:
                target_act = TargetAction(kind="Assist", member_spawn_id=101, member_revision=2)

            frames.append(
                TrajectoryFrame(
                    schema_version=OBS_SCHEMA_VERSION,
                    agent_id=slot,
                    session_id=session_id,
                    control_epoch=1,
                    episode_id=1,
                    tick_id=t,
                    episode_reset=(t == 0),
                    recurrent_reset=(t == 0),
                    fallback_tick=False,
                    source=heur,
                    obs=obs,
                    intent=AgentIntent(
                        locomotion=LocomotionIntent(kind="Idle"),
                        combat=CombatIntent(target=target_act, ability=ability),
                    ),
                )
            )

    rec_path = tmp_path / "group_inspect.eqtraj"
    n = write_eqtraj(rec_path, _header(), frames)
    write_recording_report(
        rec_path,
        RecordingReport(
            frames=n,
            bytes=rec_path.stat().st_size,
            lost=3,
            error=None,
            observation_revision=OBSERVATION_REVISION,
            group_lines_spoken=True,
        ),
    )

    report = inspect_recording(rec_path)
    tv = report["training_value"]
    fsum = tv["file"]
    by_slot = {c["slot"]: c for c in tv["by_character"]}

    assert fsum["is_group"] is True
    # Only ticks 10..14 have 4 unique spawn_ids (union across slots 1 & 2) -> 1 fight, 0.5 s!
    assert fsum["fights_with_4plus_attackers"] == 1
    assert fsum["seconds_with_4plus_attackers"] == pytest.approx(0.5)
    # Neither slot alone saw 4 attackers (max 3 each) -> proves cross-slot union by spawn_id!
    assert by_slot[1]["fights_with_4plus_attackers"] == 0
    assert by_slot[2]["fights_with_4plus_attackers"] == 0

    # Choices while hit (slot 1 ticks 2 and 11)
    assert fsum["choices_while_being_hit"] == 2
    assert fsum["choices_while_being_hit_with_calm_nearby"] == 1
    assert fsum["choices_while_being_hit_low_hp"] == 1
    assert fsum["choices_while_being_hit_calm_and_low_hp"] == 1

    # Multi-choice, switches, assist, taunt
    assert fsum["choices_among_several"] == 2
    assert fsum["target_switches"] == 3  # 2 Select + 1 Assist
    assert fsum["assists"] == 1
    assert fsum["taunts"] == 1
    assert by_slot[1]["taunts"] == 1
    assert by_slot[2]["assists"] == 1

    # Retreat (0.5 s shared group time, 0.5 s per slot — NOT 1.0 s file total!), deaths, lost
    assert fsum["retreat_sec"] == pytest.approx(0.5)
    assert by_slot[1]["retreat_sec"] == pytest.approx(0.5)
    assert by_slot[2]["retreat_sec"] == pytest.approx(0.5)
    assert fsum["deaths"] == 1
    assert by_slot[2]["deaths"] == 1
    assert fsum["lost_frames"] == 3

    # Text & JSON CLI output both work cleanly
    txt = format_inspection_report(report)
    assert "4+ attackers: 1 fight(s), 0.5s" in txt
    assert "Choices while hit: 2 (calm<=60: 1, hp<=40%: 1, calm&hp<=40%: 1)" in txt
    assert "Retreat: 0.5s | Deaths: 1 | Lost: 3" in txt

    main([str(rec_path), "--format", "text"])
    out_text = capsys.readouterr().out
    assert "group_inspect.eqtraj" in out_text
    assert "slot 1" in out_text and "slot 2" in out_text

    main([str(rec_path), "--format", "json"])
    out_json = json.loads(capsys.readouterr().out)
    assert out_json["training_value"] == tv


def test_solo_inspection_sums_independent_slots_and_ignores_walkout_and_return_moveto(
    tmp_path: Path,
) -> None:
    """Solo inspection sums independent characters and never counts WalkOut/Return as retreat."""
    frames: list[TrajectoryFrame] = []
    heur = TrajectorySource(kind="Heuristic")

    # Solo slot 1: 4 attackers on ticks 0..3 (0.4 s) -> 1 fight, 0.4 s; WalkOut (stop_radius=5.0) on
    # ticks 4..6 and Return to camp anchor (10, 20, 0) on ticks 7..9 -> 0.0 s retreat!
    # Solo slot 2: 4 attackers on ticks 0..2 (0.3 s) -> 1 fight, 0.3 s.
    # Because this is a solo file, file total sums both independent characters -> 2 fights, 0.7 s.
    for slot, session_id, n_ge4 in ((1, 6001, 4), (2, 6002, 3)):
        for t in range(10):
            base_obs = make_solo_obs(tick_ms=1000 + t * 100)
            if t < n_ge4:
                actors = tuple(
                    make_actor(
                        spawn_id=500 + slot * 10 + i,
                        revision=1,
                        distance=10.0,
                        is_hitting_me=True,
                        hitting_group_member=None,
                        goal_authorized=True,
                    )
                    for i in range(4)
                )
                goal = GoalDirective(
                    kind="HoldCamp", x=10.0, y=20.0, z=0.0, radius=40.0, role="Solo"
                )
            elif t < 7:
                actors = ()
                goal = GoalDirective(kind="MoveTo", x=80.0, y=80.0, z=0.0, stop_radius=5.0)
            else:
                # Returning puller: MoveTo camp anchor (10, 20, 0) with a vetoed attacker
                # (stop_radius=15.0 or 3.0) must NEVER be miscounted as a retreat!
                actors = (
                    make_actor(
                        spawn_id=599,
                        revision=1,
                        distance=10.0,
                        is_hitting_me=True,
                        hitting_group_member=None,
                        goal_authorized=False,
                    ),
                )
                goal = GoalDirective(
                    kind="MoveTo",
                    x=10.0,
                    y=20.0,
                    z=0.0,
                    stop_radius=15.0 if slot == 1 else 3.0,
                )

            obs = dataclasses.replace(
                base_obs,
                goal=goal,
                self_state=dataclasses.replace(
                    base_obs.self_state, pos=(10.0, 20.0, 0.0), vel=(0.0, 0.0, 0.0)
                ),
                target=actors[0] if actors else None,
                nearby=actors,
                events=(),
            )
            # Also split slot 1's 4-attacker fight across episode_id 1 -> 2 at tick 2 (100 ms apart)
            # to prove goal-switch episode bumps do NOT split one continuous fight into two!
            ep_id = 2 if (slot == 1 and t >= 2) else 1
            frames.append(
                TrajectoryFrame(
                    schema_version=OBS_SCHEMA_VERSION,
                    agent_id=slot,
                    session_id=session_id,
                    control_epoch=1,
                    episode_id=ep_id,
                    tick_id=t,
                    episode_reset=(t == 0),
                    recurrent_reset=(t == 0),
                    fallback_tick=False,
                    source=heur,
                    obs=obs,
                    intent=AgentIntent(
                        locomotion=LocomotionIntent(kind="Idle"), combat=CombatIntent()
                    ),
                )
            )

    rec_path = tmp_path / "solo_inspect.eqtraj"
    n = write_eqtraj(rec_path, _header(), frames)
    write_recording_report(
        rec_path,
        RecordingReport(
            frames=n,
            bytes=rec_path.stat().st_size,
            lost=0,
            observation_revision=OBSERVATION_REVISION,
        ),
    )

    tv = inspect_recording(rec_path)["training_value"]
    fsum = tv["file"]
    assert fsum["is_group"] is False
    assert fsum["fights_with_4plus_attackers"] == 2
    assert fsum["seconds_with_4plus_attackers"] == pytest.approx(0.7)
    assert fsum["retreat_sec"] == pytest.approx(0.0)
    assert fsum["deaths"] == 0
    assert fsum["lost_frames"] == 0


def test_inspection_preserves_given_path_in_text_and_json_for_same_basename_runs(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """Multiple `run.eqtraj` recordings show the path as given in both text headings and JSON."""
    heur = TrajectorySource(kind="Heuristic")
    rel_paths = ["TRG2/out/run.eqtraj", "TRG3/out/run.eqtraj"]
    for idx, rel in enumerate(rel_paths, start=1):
        rec_path = tmp_path / rel
        rec_path.parent.mkdir(parents=True, exist_ok=True)
        frame = TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=1,
            session_id=7000 + idx,
            control_epoch=1,
            episode_id=1,
            tick_id=0,
            episode_reset=True,
            recurrent_reset=True,
            fallback_tick=False,
            source=heur,
            obs=make_solo_obs(tick_ms=1000),
            intent=AgentIntent(locomotion=LocomotionIntent(kind="Idle"), combat=CombatIntent()),
        )
        n = write_eqtraj(rec_path, _header(), [frame])
        write_recording_report(
            rec_path,
            RecordingReport(
                frames=n,
                bytes=rec_path.stat().st_size,
                lost=0,
                observation_revision=OBSERVATION_REVISION,
            ),
        )

    monkeypatch.chdir(tmp_path)

    main([*rel_paths, "--format", "text"])
    out_text = capsys.readouterr().out
    assert "=== TRG2/out/run.eqtraj (" in out_text
    assert "=== TRG3/out/run.eqtraj (" in out_text
    assert "=== run.eqtraj (" not in out_text

    main([*rel_paths, "--format", "json"])
    out_json = json.loads(capsys.readouterr().out)
    assert isinstance(out_json, list)
    assert [r["path"] for r in out_json] == rel_paths
    assert [r["file"] for r in out_json] == ["run.eqtraj", "run.eqtraj"]

    # Legacy dict without `path` still formats using `file`.
    legacy = {k: v for k, v in out_json[0].items() if k != "path"}
    assert format_inspection_report(legacy).startswith("=== run.eqtraj (")


def test_flicker_metric_counts_reversals_within_one_second_per_slot(tmp_path: Path) -> None:
    """Counts attack, target, and movement reversals <=1000ms per slot without false positives."""
    heur = TrajectorySource(kind="Model", model_id="bc_copy")
    mob_a = make_actor(spawn_id=401, revision=1, distance=8.0)
    mob_b = make_actor(spawn_id=402, revision=1, distance=10.0)
    mob_c = make_actor(spawn_id=403, revision=1, distance=12.0)

    def _frame(
        *,
        slot: int,
        tick_id: int,
        tick_ms: int,
        obs_atk: bool,
        cmd_atk: bool | None,
        obs_tgt: int | None,
        cmd_tgt: TargetAction | None,
        loco_kind: str,
        events: tuple[AgentEvent, ...] = (),
    ) -> TrajectoryFrame:
        tgt_map = {401: mob_a, 402: mob_b, 403: mob_c}
        base = make_group_obs(tick_ms=tick_ms)
        obs = dataclasses.replace(
            base,
            self_state=dataclasses.replace(base.self_state, auto_attack_on=obs_atk),
            target=None if obs_tgt is None else tgt_map[obs_tgt],
            nearby=(mob_a, mob_b, mob_c),
            events=events,
        )
        loco = (
            LocomotionIntent(kind="StickTarget", spawn_id=obs_tgt or 401, revision=1)
            if loco_kind == "StickTarget"
            else LocomotionIntent(kind=loco_kind)  # type: ignore[arg-type]
        )
        return TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=slot,
            session_id=8000 + slot,
            control_epoch=1,
            episode_id=1,
            tick_id=tick_id,
            episode_reset=(tick_id == 0),
            recurrent_reset=(tick_id == 0),
            fallback_tick=False,
            source=heur,
            obs=obs,
            intent=AgentIntent(
                locomotion=loco,
                combat=CombatIntent(target=cmd_tgt, auto_attack=cmd_atk),
            ),
        )

    frames: list[TrajectoryFrame] = [
        # Slot 1:
        # - Attack on same target 401: False -> True at t=1000, True -> False at t=1400 => +1!
        # - Movement on same target 401: StickTarget -> Idle at t=1000, Idle -> StickTarget
        #   at t=1900 (900ms) => +1!
        # - Target: 401 -> 402 at t=2200, 402 -> 401 at t=2800 (dt=600ms <=1000ms) => +1!
        # - Then server drops attack without command at t=4500, policy turns on at t=4800 => 0!
        #   Then 401 -> 402 at t=4500, 402 -> 403 at t=4800 (3-way progression) => 0!
        #   Then AttackOff and Idle at t=7100 (1300 and 1600ms, both >1000ms) => 0!
        _frame(
            slot=1,
            tick_id=0,
            tick_ms=900,
            obs_atk=False,
            cmd_atk=None,
            obs_tgt=401,
            cmd_tgt=None,
            loco_kind="StickTarget",
        ),
        _frame(
            slot=1,
            tick_id=1,
            tick_ms=1000,
            obs_atk=False,
            cmd_atk=True,
            obs_tgt=401,
            cmd_tgt=None,
            loco_kind="Idle",
        ),
        _frame(
            slot=1,
            tick_id=2,
            tick_ms=1400,
            obs_atk=True,
            cmd_atk=False,
            obs_tgt=401,
            cmd_tgt=None,
            loco_kind="Idle",
        ),
        _frame(
            slot=1,
            tick_id=3,
            tick_ms=1900,
            obs_atk=False,
            cmd_atk=None,
            obs_tgt=401,
            cmd_tgt=None,
            loco_kind="StickTarget",
        ),
        _frame(
            slot=1,
            tick_id=4,
            tick_ms=3200,
            obs_atk=False,
            cmd_atk=None,
            obs_tgt=401,
            cmd_tgt=TargetAction(kind="Select", spawn_id=402, revision=1),
            loco_kind="Idle",
        ),
        _frame(
            slot=1,
            tick_id=5,
            tick_ms=3800,
            obs_atk=False,
            cmd_atk=None,
            obs_tgt=402,
            cmd_tgt=TargetAction(kind="Select", spawn_id=401, revision=1),
            loco_kind="Idle",
        ),
        # Server auto-attack drop (no command) + 3-way target progression + >1s movement change.
        _frame(
            slot=1,
            tick_id=6,
            tick_ms=5500,
            obs_atk=False,
            cmd_atk=None,
            obs_tgt=401,
            cmd_tgt=TargetAction(kind="Select", spawn_id=402, revision=1),
            loco_kind="StickTarget",
        ),
        _frame(
            slot=1,
            tick_id=7,
            tick_ms=5600,
            obs_atk=False,
            cmd_atk=None,
            obs_tgt=402,
            cmd_tgt=None,
            loco_kind="StickTarget",
        ),
        _frame(
            slot=1,
            tick_id=8,
            tick_ms=5800,
            obs_atk=False,
            cmd_atk=True,
            obs_tgt=402,
            cmd_tgt=TargetAction(kind="Select", spawn_id=403, revision=1),
            loco_kind="StickTarget",
        ),
        _frame(
            slot=1,
            tick_id=9,
            tick_ms=7100,
            obs_atk=True,
            cmd_atk=False,
            obs_tgt=403,
            cmd_tgt=None,
            loco_kind="Idle",
        ),
        # Slot 2: zero flickers (steady combat).
        _frame(
            slot=2,
            tick_id=0,
            tick_ms=1000,
            obs_atk=True,
            cmd_atk=None,
            obs_tgt=401,
            cmd_tgt=None,
            loco_kind="StickTarget",
        ),
        _frame(
            slot=2,
            tick_id=1,
            tick_ms=1100,
            obs_atk=True,
            cmd_atk=None,
            obs_tgt=401,
            cmd_tgt=None,
            loco_kind="StickTarget",
        ),
    ]

    rec_path = tmp_path / "flicker.eqtraj"
    n = write_eqtraj(rec_path, _header(), frames)
    write_recording_report(
        rec_path,
        RecordingReport(
            frames=n,
            bytes=rec_path.stat().st_size,
            lost=0,
            observation_revision=OBSERVATION_REVISION,
            group_lines_spoken=True,
        ),
    )

    rep = inspect_recording(rec_path)
    flk = rep["flicker"]
    assert flk["window_ms"] == 1000
    assert flk["attack"] == 1
    assert flk["target"] == 1
    assert flk["movement"] == 1
    assert flk["total"] == 3
    by_slot = {c["slot"]: c for c in flk["by_character"]}
    assert by_slot[1]["attack"] == 1
    assert by_slot[1]["target"] == 1
    assert by_slot[1]["movement"] == 1
    assert by_slot[1]["total"] == 3
    assert by_slot[2]["total"] == 0

    rendered = format_inspection_report(rep)
    assert "Flicker (<=1000ms): total=3 (attack=1, target=1, movement=1)" in rendered
    assert "flicker=3(atk=1,tgt=1,mov=1," in rendered


@pytest.mark.parametrize(
    ("name", "rows", "expected"),
    [
        # Each row: tick_ms, target seen, attack seen, Select sent, attack sent, followed, answered.
        (
            "helps with 401, which dies, and goes back to 402",
            [
                (0, 402, True, None, None, 402, True),
                (100, 402, True, 401, None, 402, True),
                (200, 401, True, None, None, 401, True),
                (700, None, False, 402, None, None, True),
                (800, 402, False, None, True, 402, True),
                (900, 402, True, None, None, 402, True),
            ],
            (0, 0, 0),
        ),
        (
            "401 dies right after it was chosen, and nobody is left",
            [
                (0, None, False, None, None, None, True),
                (100, None, False, 401, None, None, True),
                (200, 401, False, None, True, 401, True),
                (700, None, False, None, None, None, True),
                (800, None, False, None, None, None, True),
            ],
            (0, 0, 0),
        ),
        (
            "401 dies after a long fight, and 402 is next",
            [
                (0, 401, True, None, None, 401, True),
                (100, None, False, None, None, None, True),
                (200, None, False, 402, None, None, True),
                (300, 402, False, None, True, 402, True),
            ],
            (0, 0, 0),
        ),
        (
            "the client refuses the new target",
            [
                (0, 401, True, None, None, 401, True),
                (100, 401, True, 402, None, 401, True),
                (200, 401, True, None, None, 401, True),
            ],
            (0, 0, 0),
        ),
        (
            "one answer comes too late",
            [
                (0, 401, True, None, None, 401, True),
                (100, 401, True, None, None, None, False),
                (200, 401, True, None, None, 401, True),
            ],
            (0, 0, 0),
        ),
        (
            "the policy switches targets cleanly (1-tick pause on Select, then re-engages)",
            [
                (0, 401, True, None, None, 401, True),
                (100, 401, True, 402, False, None, True),
                (200, 402, False, None, True, 402, True),
                (300, 402, True, None, None, 402, True),
            ],
            (0, 0, 0),
        ),
        (
            "a pause of two ticks after a change of target IS counted as flicker",
            [
                (0, 401, True, None, None, 401, True),
                (100, 401, True, 402, False, None, True),
                (200, 402, False, None, None, None, True),
                (300, 402, False, None, True, 402, True),
                (400, 402, True, None, None, 402, True),
            ],
            (1, 0, 1),
        ),
        (
            "a pause after a change of target that a late answer makes two ticks long IS counted",
            [
                (0, 401, True, None, None, 401, True),
                (100, 401, True, 402, False, None, True),
                (200, 402, False, None, None, None, False),
                (300, 402, False, None, True, 402, True),
                (400, 402, True, None, None, 402, True),
            ],
            (1, 0, 1),
        ),
        (
            "one tick of attacking and moving after a change of target is no pause",
            [
                (0, 401, False, None, None, None, True),
                (100, 401, False, 402, True, 402, True),
                (200, 402, True, None, False, None, True),
                (300, 402, False, None, None, None, True),
            ],
            (1, 0, 1),
        ),
        (
            "the policy jumps back and forth between two targets within a second",
            [
                (0, 401, True, None, None, 401, True),
                (100, 401, True, 402, False, None, True),
                (200, 402, False, 401, True, 401, True),
                (300, 401, True, None, None, 401, True),
            ],
            (0, 1, 0),
        ),
        (
            "the policy flickers attack and movement on the same target without a stun",
            [
                (0, 401, False, None, True, 401, True),
                (200, 401, True, None, False, None, True),
                (400, 401, False, None, True, 401, True),
                (500, 401, True, None, None, 401, True),
            ],
            (2, 0, 1),
        ),
    ],
)
def test_flicker_counts_only_what_the_policy_took_back(
    name: str,
    rows: list[tuple[int, int | None, bool, int | None, bool | None, int | None, bool]],
    expected: tuple[int, int, int],
) -> None:
    """Ordinary kills, target switches, refused commands and late answers aren't flicker."""
    mobs = {i: make_actor(spawn_id=i, revision=1, distance=8.0) for i in (401, 402)}
    frames = []
    for tick_id, (tick_ms, seen, attacking, select, attack, follow, answered) in enumerate(rows):
        base = make_group_obs(tick_ms=tick_ms)
        frames.append(
            TrajectoryFrame(
                schema_version=OBS_SCHEMA_VERSION,
                agent_id=1,
                session_id=8001,
                control_epoch=1,
                episode_id=1,
                tick_id=tick_id,
                episode_reset=tick_id == 0,
                recurrent_reset=tick_id == 0,
                fallback_tick=not answered,
                source=TrajectorySource(kind="Model", model_id="bc_copy"),
                obs=dataclasses.replace(
                    base,
                    self_state=dataclasses.replace(base.self_state, auto_attack_on=attacking),
                    target=None if seen is None else mobs[seen],
                    nearby=tuple(mobs.values()),
                    events=(),
                ),
                intent=AgentIntent(
                    locomotion=LocomotionIntent()
                    if follow is None
                    else LocomotionIntent(kind="StickTarget", spawn_id=follow, revision=1),
                    combat=CombatIntent(
                        target=None
                        if select is None
                        else TargetAction(kind="Select", spawn_id=select, revision=1),
                        auto_attack=attack,
                    ),
                ),
            )
        )
    assert _count_segment_flickers(frames) == expected, name


def test_flicker_skips_stun_and_resets_attack_and_movement_on_clear() -> None:
    """Stunned ticks and Clear target changes reset attack/movement; unstunned flicker counts."""
    mob_a = make_actor(spawn_id=401, revision=1, distance=8.0)

    def _f(
        tick_id: int,
        tick_ms: int,
        *,
        stunned: bool = False,
        obs_tgt: int | None = 401,
        obs_atk: bool = False,
        cmd_tgt: TargetAction | None = None,
        cmd_atk: bool | None = None,
        stick: bool = False,
    ) -> TrajectoryFrame:
        base = make_group_obs(tick_ms=tick_ms)
        return TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=1,
            session_id=8002,
            control_epoch=1,
            episode_id=1,
            tick_id=tick_id,
            episode_reset=tick_id == 0,
            recurrent_reset=tick_id == 0,
            fallback_tick=False,
            source=TrajectorySource(kind="Model", model_id="bc_copy"),
            obs=dataclasses.replace(
                base,
                self_state=dataclasses.replace(
                    base.self_state,
                    stunned=stunned,
                    auto_attack_on=obs_atk,
                ),
                target=mob_a if obs_tgt == 401 else None,
                nearby=(mob_a,),
                events=(),
            ),
            intent=AgentIntent(
                locomotion=(
                    LocomotionIntent(kind="StickTarget", spawn_id=401, revision=1)
                    if stick
                    else LocomotionIntent()
                ),
                combat=CombatIntent(target=cmd_tgt, auto_attack=cmd_atk),
            ),
        )

    # 1) Stunned ticks are left out; resuming immediately OR after a 1-tick pause -> (0, 0, 0).
    stun_frames = [
        _f(0, 0, obs_atk=False, cmd_atk=True, stick=True),
        _f(1, 100, stunned=True, obs_atk=True, cmd_atk=False, stick=False),
        _f(2, 200, stunned=True, obs_atk=False, stick=False),
        _f(3, 300, stunned=False, obs_atk=False, cmd_atk=True, stick=True),
        _f(4, 400, stunned=False, obs_atk=True, stick=True),
    ]
    assert _count_segment_flickers(stun_frames) == (0, 0, 0)

    stun_one_tick_pause = [
        _f(0, 0, obs_atk=False, cmd_atk=True, stick=True),
        _f(1, 100, stunned=True, obs_atk=True, cmd_atk=False, stick=False),
        _f(2, 200, stunned=False, obs_atk=False, cmd_atk=None, stick=False),
        _f(3, 300, stunned=False, obs_atk=False, cmd_atk=True, stick=True),
        _f(4, 400, stunned=False, obs_atk=True, stick=True),
    ]
    assert _count_segment_flickers(stun_one_tick_pause) == (0, 0, 0)

    # A 2-tick pause after stun ends IS counted!
    stun_two_tick_pause = [
        _f(0, 0, obs_atk=True, cmd_atk=None, stick=True),
        _f(1, 100, stunned=True, obs_atk=True, cmd_atk=False, stick=False),
        _f(2, 200, stunned=False, obs_atk=False, cmd_atk=None, stick=False),
        _f(3, 300, stunned=False, obs_atk=False, cmd_atk=None, stick=False),
        _f(4, 400, stunned=False, obs_atk=False, cmd_atk=True, stick=True),
    ]
    assert _count_segment_flickers(stun_two_tick_pause) == (1, 0, 1)

    # 2) Policy clears target (1-tick pause on attack & stick), then re-selects same target ->
    #    target flicker counts (1), attack & movement stay uncounted 1-tick pauses (0, 0).
    clear_frames = [
        _f(0, 0, obs_tgt=401, obs_atk=True, stick=True),
        _f(
            1,
            100,
            obs_tgt=401,
            obs_atk=True,
            cmd_tgt=TargetAction(kind="Clear"),
            cmd_atk=False,
            stick=False,
        ),
        _f(
            2,
            200,
            obs_tgt=None,
            obs_atk=False,
            cmd_tgt=TargetAction(kind="Select", spawn_id=401, revision=1),
            cmd_atk=True,
            stick=True,
        ),
        _f(3, 300, obs_tgt=401, obs_atk=True, stick=True),
    ]
    assert _count_segment_flickers(clear_frames) == (0, 1, 0)

    # 3) Real attack flicker (on -> off -> on) on same target with no stun -> counts cleanly!
    real_atk_frames = [
        _f(0, 0, obs_atk=True, stick=True),
        _f(1, 100, obs_atk=True, cmd_atk=False, stick=True),
        _f(2, 300, obs_atk=False, cmd_atk=True, stick=True),
        _f(3, 400, obs_atk=True, stick=True),
    ]
    assert _count_segment_flickers(real_atk_frames) == (1, 0, 0)


def test_flicker_excludes_dead_and_walkback_time_and_evaluates_role_bars(tmp_path: Path) -> None:
    """Dead/unconscious/walk-back ticks are excluded from playing time and flickers; bars check."""
    from eq_agent_trainer.dataset import (
        FlickerBand,
        FlickerQualityBars,
        RecordingFlickerSummary,
        RoleFlickerStats,
        SlotFlickerStats,
        evaluate_flicker_bars,
        summarize_flicker_baseline,
    )

    heur = TrajectorySource(kind="Model", model_id="bc_copy")
    mob_a = make_actor(spawn_id=401, revision=1, distance=8.0)

    def _mk(
        *,
        slot: int,
        role: str,
        tick_id: int,
        tick_ms: int,
        goal_kind: str = "HoldCamp",
        posture: str = "Standing",
        unconscious: bool = False,
        events: tuple[AgentEvent, ...] = (),
        cmd_atk: bool | None = None,
        obs_atk: bool = False,
        loco_kind: str = "Idle",
    ) -> TrajectoryFrame:
        base = make_group_obs(tick_ms=tick_ms)
        goal = (
            GoalDirective(
                kind="HoldCamp",
                x=10.0,
                y=20.0,
                z=0.0,
                radius=30.0,
                role=role,  # type: ignore[arg-type]
            )
            if goal_kind == "HoldCamp"
            else GoalDirective(kind="MoveTo", x=10.0, y=20.0, z=0.0, stop_radius=5.0)
        )
        obs = dataclasses.replace(
            base,
            goal=goal,
            self_state=dataclasses.replace(
                base.self_state,
                pos=(10.0, 20.0, 0.0),
                posture=posture,  # type: ignore[arg-type]
                unconscious=unconscious,
                auto_attack_on=obs_atk,
            ),
            target=mob_a,
            nearby=(mob_a,),
            events=events,
        )
        loco = (
            LocomotionIntent(kind="StickTarget", spawn_id=401, revision=1)
            if loco_kind == "StickTarget"
            else LocomotionIntent(kind=loco_kind)  # type: ignore[arg-type]
        )
        return TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=slot,
            session_id=9000 + slot,
            control_epoch=1,
            episode_id=1,
            tick_id=tick_id,
            episode_reset=(tick_id == 0),
            recurrent_reset=(tick_id == 0),
            fallback_tick=False,
            source=heur,
            obs=obs,
            intent=AgentIntent(
                locomotion=loco,
                combat=CombatIntent(auto_attack=cmd_atk),
            ),
        )

    # Slot 1 (MainTank): 10 alive playing ticks (1.0 s) with 1 attack flicker, plus 10 ticks of
    # unconscious + SelfDied + MoveTo walk-back (1.0 s) with rapid Idle/StickTarget toggles that
    # must NOT count as flickers or playing time.
    # Slot 2 (MeleeDps): 20 alive playing ticks (2.0 s) with 0 flickers.
    frames: list[TrajectoryFrame] = []
    for t in range(10):
        frames.append(
            _mk(
                slot=1,
                role="MainTank",
                tick_id=t,
                tick_ms=1000 + t * 100,
                obs_atk=(t in (3, 4)),
                cmd_atk=(True if t == 2 else (False if t == 4 else None)),
            )
        )
    frames.append(
        _mk(
            slot=1,
            role="MainTank",
            tick_id=10,
            tick_ms=2000,
            unconscious=True,
            loco_kind="StickTarget",
        )
    )
    frames.append(
        _mk(
            slot=1,
            role="MainTank",
            tick_id=11,
            tick_ms=2100,
            posture="Dead",
            events=(AgentEvent(kind="SelfDied"),),
            loco_kind="Idle",
        )
    )
    for t in range(12, 20):
        frames.append(
            _mk(
                slot=1,
                role="MainTank",
                tick_id=t,
                tick_ms=1000 + t * 100,
                goal_kind="MoveTo",
                loco_kind="StickTarget" if t % 2 == 0 else "Idle",
            )
        )
    for t in range(20):
        frames.append(_mk(slot=2, role="MeleeDps", tick_id=t, tick_ms=1000 + t * 100))

    rec_path = tmp_path / "dead_time_flicker.eqtraj"
    n = write_eqtraj(rec_path, _header(), frames)
    write_recording_report(
        rec_path,
        RecordingReport(
            frames=n,
            bytes=rec_path.stat().st_size,
            lost=0,
            observation_revision=OBSERVATION_REVISION,
            group_lines_spoken=True,
        ),
    )

    rep = inspect_recording(rec_path, flicker_bars=None)
    flk = rep["flicker"]
    # Explicit `flicker_bars=None` prints "no bar set" beside uncounted 1-tick pauses.
    assert "bars" not in flk
    assert "bars_verdict" not in flk
    assert "Flicker bars: no bar set (uncounted 1-tick pauses: 0 [atk=0, mov=0])" in (
        format_inspection_report(rep)
    )
    # Default `inspect_recording` uses the built-in design bars.
    rep_default = inspect_recording(rec_path)
    assert rep_default["flicker"]["bars_verdict"]["worst"] == "too_much"
    by_slot = {c["slot"]: c for c in flk["by_character"]}
    assert by_slot[1]["frames"] == 20
    assert by_slot[1]["playing_frames"] == 10
    assert by_slot[1]["playing_sec"] == pytest.approx(1.0, abs=0.05)
    assert by_slot[1]["dead_or_return_sec"] == pytest.approx(1.0, abs=0.05)
    assert by_slot[1]["attack"] == 1
    assert by_slot[1]["movement"] == 0
    assert by_slot[1]["attack_per_hour"] == pytest.approx(3600.0, abs=1.0)
    assert by_slot[2]["playing_frames"] == 20
    assert by_slot[2]["playing_sec"] == pytest.approx(2.0, abs=0.05)
    assert flk["main_tank"]["slots"] == [1]
    assert flk["helpers"]["slots"] == [2]
    # One flicker in the three seconds that the two played, however short the tank lived.
    assert flk["all"]["attack_per_hour"] == pytest.approx(1200.0, abs=1.0)

    def _synth(
        tank_atk: float,
        tank_mov: float,
        tank_tgt: float,
        hlp_atk: float,
        hlp_mov: float,
        hlp_tgt: float,
    ) -> RecordingFlickerSummary:
        s1 = SlotFlickerStats(
            slot=1,
            roles=("MainTank",),
            frames=36000,
            playing_frames=36000,
            duration_sec=3600.0,
            playing_sec=3600.0,
            attack=round(tank_atk),
            movement=round(tank_mov),
            target=round(tank_tgt),
        )
        s2 = SlotFlickerStats(
            slot=2,
            roles=("MeleeDps",),
            frames=36000,
            playing_frames=36000,
            duration_sec=3600.0,
            playing_sec=3600.0,
            attack=round(hlp_atk),
            movement=round(hlp_mov),
            target=round(hlp_tgt),
        )
        all_r = RoleFlickerStats(
            slots=(1, 2),
            frames=72000,
            playing_frames=72000,
            duration_sec=7200.0,
            playing_sec=7200.0,
            attack=s1.attack + s2.attack,
            target=s1.target + s2.target,
            movement=s1.movement + s2.movement,
        )
        t_r = RoleFlickerStats(
            slots=(1,),
            frames=36000,
            playing_frames=36000,
            duration_sec=3600.0,
            playing_sec=3600.0,
            attack=s1.attack,
            target=s1.target,
            movement=s1.movement,
        )
        h_r = RoleFlickerStats(
            slots=(2,),
            frames=36000,
            playing_frames=36000,
            duration_sec=3600.0,
            playing_sec=3600.0,
            attack=s2.attack,
            target=s2.target,
            movement=s2.movement,
        )
        return RecordingFlickerSummary(
            window_ms=1000,
            attack=all_r.attack,
            target=all_r.target,
            movement=all_r.movement,
            total=all_r.total,
            by_character=(s1, s2),
            all=all_r,
            main_tank=t_r,
            helpers=h_r,
        )

    b1 = _synth(30, 50, 0, 10, 30, 0)
    b2 = _synth(50, 70, 2, 10, 50, 0)
    baseline = summarize_flicker_baseline([b1, b2], run_names=["R1", "R2"])
    assert baseline.main_tank.attack.mean_per_hour == pytest.approx(40.0)
    assert baseline.main_tank.attack.max_single_run_per_hour == pytest.approx(50.0)
    assert baseline.main_tank.attack.max_run_name == "R2"
    bars = FlickerQualityBars.from_baseline(
        baseline,
        target=FlickerBand(fine_up_to=3.0, too_much_above=6.0),
        max_total_per_hour=100.0,
    )

    v_fine = evaluate_flicker_bars(_synth(50, 60, 3, 10, 20, 0), bars)
    assert v_fine["worst"] == "fine"
    assert v_fine["noticed"] == []
    assert v_fine["too_much"] == []

    v_not = evaluate_flicker_bars(_synth(60, 60, 4, 10, 20, 0), bars)
    assert v_not["worst"] == "noticed"
    assert "main_tank:attack" in v_not["noticed"]
    assert "main_tank:target" in v_not["noticed"]
    # Both characters' hours count for the group as a whole: four in two hours are fine.
    assert "all:target" not in v_not["noticed"]
    assert v_not["too_much"] == []

    v_bad = evaluate_flicker_bars(_synth(85, 100, 7, 10, 58, 0), bars)
    assert v_bad["worst"] == "too_much"
    assert "main_tank:attack" in v_bad["too_much"]
    assert "main_tank:target" in v_bad["too_much"]
    assert v_bad["total_cap"] == "too_much"
    assert "all:total_cap" in v_bad["too_much"]

    rep_with_bars = inspect_recording(rec_path, flicker_bars=bars)
    assert rep_with_bars["flicker"]["bars_verdict"]["worst"] == "too_much"
    rendered_bars = format_inspection_report(rep_with_bars)
    assert "Flicker bars: too much (check film):" in rendered_bars

    nobody = dataclasses.replace(
        b1, all=RoleFlickerStats(), main_tank=RoleFlickerStats(), helpers=RoleFlickerStats()
    )
    unmeasured = evaluate_flicker_bars(nobody, bars)
    assert unmeasured["worst"] is None
    assert unmeasured["total_cap"] is None
    rep["flicker"]["bars_verdict"] = unmeasured
    assert "Flicker bars: not measurable (nobody played)" in format_inspection_report(rep)

    # Multi-run set check: built-in design bars + 2 spike runs (>20 per char/kind) => too_much!
    from eq_agent_trainer.dataset import DEFAULT_FLICKER_QUALITY_BARS, evaluate_flicker_run_set

    clean_run = _synth(4, 10, 2, 4, 10, 1)
    spike_run_a = _synth(21, 10, 0, 2, 8, 0)
    spike_run_b = _synth(2, 22, 0, 2, 8, 0)
    v_one_spike = evaluate_flicker_run_set(
        [clean_run, clean_run, spike_run_a],
        DEFAULT_FLICKER_QUALITY_BARS,
        run_names=["R1", "R2", "R3"],
    )
    assert len(v_one_spike["spike_runs"]) == 1
    assert "single_run_spikes(1)" in v_one_spike["noticed"]
    assert "single_run_spikes(1)" not in v_one_spike["too_much"]
    v_two_spikes = evaluate_flicker_run_set(
        [clean_run, spike_run_a, spike_run_b],
        DEFAULT_FLICKER_QUALITY_BARS,
        run_names=["R1", "R2", "R3"],
    )
    assert len(v_two_spikes["spike_runs"]) == 2
    assert "single_run_spikes(2)" in v_two_spikes["too_much"]
    assert v_two_spikes["worst"] == "too_much"
