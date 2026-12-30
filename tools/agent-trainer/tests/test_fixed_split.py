"""Unit tests for fixed split manifests (`--split-file`), leakage prevention, and SHA-256."""

from __future__ import annotations

import dataclasses
import json
from pathlib import Path

import pytest
import torch

from eq_agent_trainer.constants import OBS_SCHEMA_VERSION, OBSERVATION_REVISION
from eq_agent_trainer.contract import (
    AgentIntent,
    CombatIntent,
    GoalDirective,
    LocomotionIntent,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.dataset import (
    RecordingExclusion,
    RecordingExclusions,
    RecordingReport,
    file_sha256,
    recording_exclude_path,
    write_eqtraj,
    write_recording_exclusions,
    write_recording_report,
)
from eq_agent_trainer.model import ModelConfig
from eq_agent_trainer.train_bc import (
    BCTrainConfig,
    build_window_index,
    collate_windows,
    load_episodes_from_paths,
    split_prepared_episodes_by_manifest,
    train_bc,
)
from tests.synthetic_fixtures import make_actor, make_group_obs


def _header() -> TrajectoryFileHeader:
    return TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )


def _write_group_recording(
    rec_path: Path,
    *,
    session_base: int,
    n_ticks: int,
    hp_by_tick: dict[int, int] | None = None,
    fight_ticks: range | None = None,
) -> Path:
    rec_path.parent.mkdir(parents=True, exist_ok=True)
    heur = TrajectorySource(kind="Heuristic")
    frames: list[TrajectoryFrame] = []
    for t in range(n_ticks):
        for slot in (1, 2):
            base_obs = make_group_obs(tick_ms=10_000 * slot + t * 100)
            hp_pct = hp_by_tick.get(t, 90) if hp_by_tick is not None else 90
            in_fight = fight_ticks is not None and t in fight_ticks
            actors = (
                (
                    make_actor(
                        spawn_id=501,
                        revision=1,
                        distance=10.0,
                        is_hitting_me=(slot == 1),
                        hitting_group_member=(101 if slot == 2 else None),
                        goal_authorized=True,
                        attackable=True,
                    ),
                )
                if in_fight
                else ()
            )
            obs = dataclasses.replace(
                base_obs,
                goal=GoalDirective(
                    kind="HoldCamp",
                    x=10.0,
                    y=20.0,
                    z=0.0,
                    radius=40.0,
                    role="MainTank" if slot == 1 else "MeleeDps",
                ),
                self_state=dataclasses.replace(
                    base_obs.self_state,
                    pos=(10.0, 20.0, 0.0),
                    vel=(0.0, 0.0, 0.0),
                    hp_pct=hp_pct,
                ),
                target=actors[0] if actors else None,
                nearby=actors,
                events=(),
            )
            frames.append(
                TrajectoryFrame(
                    schema_version=OBS_SCHEMA_VERSION,
                    agent_id=slot,
                    session_id=session_base + slot,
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
                        combat=CombatIntent(),
                    ),
                )
            )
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
    return rec_path


def _write_manifest(
    path: Path, select: list[dict[str, object]], test: list[dict[str, object]]
) -> Path:
    path.write_text(
        json.dumps({"version": 1, "select": select, "test": test}, indent=2),
        encoding="utf-8",
    )
    return path


def test_fixed_split_excludes_held_out_frames_from_training_and_warmup_and_records_hashes(
    tmp_path: Path,
) -> None:
    """Held-out frames never enter training or warm-up; config.json records SHA-256 digests."""
    # 180 ticks (0.0..17.9s) per recording, all in one continuous episode_id=1.
    # Tag held-out ticks with distinct hp_pct sentinels:
    # - rec_a select stretch [4.0, 9.0) -> ticks 40..89 -> hp_pct = 13 (0.13)
    # - rec_b test stretch   [6.0, 12.0) -> ticks 60..119 -> hp_pct = 17 (0.17)
    # - all other (train) ticks -> hp_pct = 90 (0.90)
    # Also attach a real `.exclude.json` sidecar to rec_a covering ticks 170..179 on slot 2.
    hp_a = {t: 13 for t in range(40, 90)}
    hp_b = {t: 17 for t in range(60, 120)}
    rec_a = _write_group_recording(
        tmp_path / "REC_A" / "out" / "run.eqtraj", session_base=1000, n_ticks=180, hp_by_tick=hp_a
    )
    rec_b = _write_group_recording(
        tmp_path / "REC_B" / "out" / "run.eqtraj", session_base=2000, n_ticks=180, hp_by_tick=hp_b
    )
    write_recording_exclusions(
        rec_a,
        RecordingExclusions(
            exclusions=(
                RecordingExclusion(
                    slot=2,
                    from_tick=170,
                    to_tick=179,
                    episode_id=1,
                    reason="tail test exclusion",
                ),
            )
        ),
    )

    manifest = _write_manifest(
        tmp_path / "split.json",
        select=[{"recording": "REC_A", "start_sec": 4.0, "end_sec": 9.0}],
        test=[{"recording": "REC_B", "start_sec": 6.0, "end_sec": 12.0}],
    )

    cfg = BCTrainConfig(
        burn_in=32,
        train_len=64,
        window_stride=16,
        batch_size=8,
        epochs=1,
        device="cpu",
        enable_tensorboard=False,
        allow_steer=False,
        split_file=str(manifest),
    )
    prepared = load_episodes_from_paths([rec_a, rec_b], cfg)
    train_eps, select_eps, test_eps = split_prepared_episodes_by_manifest(prepared)

    assert len(train_eps) > 0
    assert len(select_eps) > 0
    assert len(test_eps) > 0

    # Check every collated training window — including all 32 burn-in warm-up frames!
    train_windows = build_window_index(
        train_eps, burn_in=cfg.burn_in, train_len=cfg.train_len, stride=cfg.window_stride
    )
    assert train_windows
    train_batch = collate_windows(
        train_eps,
        train_windows,
        burn_in=cfg.burn_in,
        train_len=cfg.train_len,
        device=torch.device("cpu"),
    )
    # Only check valid (non-padded) ticks across the ENTIRE [0 : burn_in + train_len] window,
    # explicitly including the 32-frame burn-in warm-up prefix.
    assert train_batch.self_vec.shape[1] == cfg.burn_in + cfg.train_len
    valid_train_hp = train_batch.self_vec[:, :, 0][train_batch.valid_step]
    assert valid_train_hp.numel() > 0
    assert not torch.any(torch.isclose(valid_train_hp, torch.tensor(0.13), atol=1e-3))
    assert not torch.any(torch.isclose(valid_train_hp, torch.tensor(0.17), atol=1e-3))
    assert torch.all(torch.isclose(valid_train_hp, torch.tensor(0.90), atol=1e-3))
    warmup_hp = train_batch.self_vec[:, : cfg.burn_in, 0][train_batch.valid_step[:, : cfg.burn_in]]
    assert warmup_hp.numel() > 0
    assert torch.all(torch.isclose(warmup_hp, torch.tensor(0.90), atol=1e-3))

    # Every collated selection window must contain ONLY select (0.13), never test (0.17).
    select_windows = build_window_index(
        select_eps, burn_in=cfg.burn_in, train_len=cfg.train_len, stride=cfg.train_len
    )
    assert select_windows
    select_batch = collate_windows(
        select_eps,
        select_windows,
        burn_in=cfg.burn_in,
        train_len=cfg.train_len,
        device=torch.device("cpu"),
    )
    valid_select_hp = select_batch.self_vec[:, :, 0][select_batch.valid_step]
    assert valid_select_hp.numel() > 0
    assert torch.all(torch.isclose(valid_select_hp, torch.tensor(0.13), atol=1e-3))
    assert not torch.any(torch.isclose(valid_select_hp, torch.tensor(0.17), atol=1e-3))

    # Verify every test episode contains ONLY test (0.17) frames.
    for ep in test_eps:
        assert torch.all(
            torch.isclose(torch.from_numpy(ep.self_vec[:, 0]), torch.tensor(0.17), atol=1e-3)
        )

    # End-to-end train_bc run writes SHA-256 of each recording, exclude sidecar, and manifest.
    run_dir = tmp_path / "run_out"
    res = train_bc(
        [rec_a, rec_b],
        run_dir,
        cfg,
        model_config=ModelConfig(d_model=32, n_heads=2, d_ff=64, n_entity_layers=1, gru_hidden=32),
    )
    assert res.test_episodes == len(test_eps)
    assert res.best_epoch == 1
    assert not list(run_dir.glob("model_epoch_*.pt"))
    saved_cfg = json.loads((run_dir / "config.json").read_text(encoding="utf-8"))
    assert saved_cfg["test_episodes"] == len(test_eps)
    assert len(saved_cfg["dataset_files"]) == 2
    by_path = {entry["path"]: entry for entry in saved_cfg["dataset_files"]}
    assert by_path[str(rec_a)]["sha256"] == file_sha256(rec_a)
    assert by_path[str(rec_a)]["exclude_sha256"] == file_sha256(recording_exclude_path(rec_a))
    assert by_path[str(rec_b)]["sha256"] == file_sha256(rec_b)
    assert by_path[str(rec_b)]["exclude_file"] is None
    assert by_path[str(rec_b)]["exclude_sha256"] is None
    assert saved_cfg["split_manifest"]["sha256"] == file_sha256(manifest)
    assert saved_cfg["split_manifest"]["select_frames"] == sum(ep.length for ep in select_eps)
    assert saved_cfg["split_manifest"]["test_frames"] == sum(ep.length for ep in test_eps)

    # With keep_epochs=True, every epoch checkpoint is saved and loads with weights_only=True.
    run_dir_epochs = tmp_path / "run_out_epochs"
    cfg_epochs = dataclasses.replace(cfg, epochs=2, keep_epochs=True)
    res_ep = train_bc(
        [rec_a, rec_b],
        run_dir_epochs,
        cfg_epochs,
        model_config=ModelConfig(d_model=32, n_heads=2, d_ff=64, n_entity_layers=1, gru_hidden=32),
    )
    assert 1 <= res_ep.best_epoch <= 2
    for ep_num in (1, 2):
        ep_ckpt = run_dir_epochs / f"model_epoch_{ep_num:03d}.pt"
        assert ep_ckpt.is_file()
        loaded = torch.load(ep_ckpt, map_location="cpu", weights_only=True)
        assert isinstance(loaded, dict) and loaded


def test_fixed_split_refuses_stretch_in_both_lists_or_overlapping(tmp_path: Path) -> None:
    """Refuses any stretch appearing in both `select` and `test` or overlapping within a list."""
    rec = _write_group_recording(
        tmp_path / "R1" / "out" / "run.eqtraj", session_base=3000, n_ticks=120
    )

    # Exact duplicate in select and test
    m_dup = _write_manifest(
        tmp_path / "dup.json",
        select=[{"recording": "R1", "start_sec": 2.0, "end_sec": 6.0}],
        test=[{"recording": "R1", "start_sec": 2.0, "end_sec": 6.0}],
    )
    with pytest.raises(ValueError, match="overlaps between 'select'"):
        load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(m_dup)))

    # Partial overlap between select and test
    m_part = _write_manifest(
        tmp_path / "part.json",
        select=[{"recording": "R1", "start_sec": 2.0, "end_sec": 6.0}],
        test=[{"recording": "R1", "start_sec": 5.0, "end_sec": 9.0}],
    )
    with pytest.raises(ValueError, match="overlaps between 'select'"):
        load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(m_part)))

    # Overlap within test itself
    m_within = _write_manifest(
        tmp_path / "within.json",
        select=[{"recording": "R1", "start_sec": 0.0, "end_sec": 2.0}],
        test=[
            {"recording": "R1", "start_sec": 3.0, "end_sec": 7.0},
            {"recording": "R1", "start_sec": 6.0, "end_sec": 10.0},
        ],
    )
    with pytest.raises(ValueError, match="overlapping stretches in 'test'"):
        load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(m_within)))


def test_fixed_split_refuses_missing_ambiguous_or_empty_stretch(tmp_path: Path) -> None:
    """Refuses missing/ambiguous recordings or stretches matching zero kept frames."""
    rec1 = _write_group_recording(
        tmp_path / "R1" / "out" / "run.eqtraj", session_base=4000, n_ticks=100
    )
    rec2 = _write_group_recording(
        tmp_path / "R2" / "out" / "run.eqtraj", session_base=5000, n_ticks=100
    )

    # Missing recording name
    m_missing = _write_manifest(
        tmp_path / "missing.json",
        select=[{"recording": "R1", "start_sec": 0.0, "end_sec": 4.0}],
        test=[{"recording": "R99", "start_sec": 0.0, "end_sec": 4.0}],
    )
    with pytest.raises(ValueError, match="does not exist in the provided recordings"):
        load_episodes_from_paths(
            [rec1, rec2], BCTrainConfig(device="cpu", split_file=str(m_missing))
        )

    # Ambiguous basename ("run.eqtraj" matches both R1 and R2)
    m_ambig = _write_manifest(
        tmp_path / "ambig.json",
        select=[{"recording": "run.eqtraj", "start_sec": 0.0, "end_sec": 4.0}],
        test=[],
    )
    with pytest.raises(ValueError, match="matched 2 recordings"):
        load_episodes_from_paths([rec1, rec2], BCTrainConfig(device="cpu", split_file=str(m_ambig)))

    # Time range past end of recording (0 kept frames)
    m_past = _write_manifest(
        tmp_path / "past.json",
        select=[{"recording": "R1", "start_sec": 0.0, "end_sec": 4.0}],
        test=[{"recording": "R2", "start_sec": 50.0, "end_sec": 60.0}],
    )
    with pytest.raises(ValueError, match="matches zero kept frames"):
        load_episodes_from_paths([rec1, rec2], BCTrainConfig(device="cpu", split_file=str(m_past)))


def test_fixed_split_refuses_stretch_cutting_fight_and_accepts_quiet_gap_borders(
    tmp_path: Path,
) -> None:
    """Refuses stretches cutting an active fight in two; accepts quiet-gap borders."""
    # Fight spans ticks 30..70 (shared clock 3.0s..7.0s) inside a 14.0s recording.
    rec = _write_group_recording(
        tmp_path / "F1" / "out" / "run.eqtraj",
        session_base=6000,
        n_ticks=140,
        fight_ticks=range(30, 71),
    )

    # Start cuts fight in two (start_sec=5.0 inside [3.0, 7.0])
    m_cut_start = _write_manifest(
        tmp_path / "cut_start.json",
        select=[{"recording": "F1", "start_sec": 5.0, "end_sec": 10.0}],
        test=[],
    )
    with pytest.raises(ValueError, match="cuts fight"):
        load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(m_cut_start)))

    # End cuts fight in two (end_sec=5.0 inside [3.0, 7.0])
    m_cut_end = _write_manifest(
        tmp_path / "cut_end.json",
        select=[{"recording": "F1", "start_sec": 1.0, "end_sec": 5.0}],
        test=[],
    )
    with pytest.raises(ValueError, match="cuts fight"):
        load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(m_cut_end)))

    # Half-open end on the last combat tick (7.0s) splits tick 70 from 30..69 -> refused.
    m_cut_exact = _write_manifest(
        tmp_path / "cut_exact.json",
        select=[{"recording": "F1", "start_sec": 2.0, "end_sec": 7.0}],
        test=[],
    )
    with pytest.raises(ValueError, match="cuts fight"):
        load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(m_cut_exact)))

    # Borders placed in quiet gaps ([2.0, 8.0) covers the whole fight) -> passes.
    m_clean = _write_manifest(
        tmp_path / "clean.json",
        select=[{"recording": "F1", "start_sec": 10.0, "end_sec": 13.0}],
        test=[{"recording": "F1", "start_sec": 2.0, "end_sec": 8.0}],
    )
    prepared = load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(m_clean)))
    train_eps, select_eps, test_eps = split_prepared_episodes_by_manifest(prepared)
    assert len(train_eps) > 0 and len(select_eps) > 0 and len(test_eps) > 0


def _exclude_ticks(rec: Path, first: int, last: int) -> None:
    write_recording_exclusions(
        rec,
        RecordingExclusions(
            exclusions=tuple(
                RecordingExclusion(
                    slot=slot, from_tick=first, to_tick=last, episode_id=1, reason="test"
                )
                for slot in (1, 2)
            )
        ),
    )


def test_exclusions_never_move_a_fixed_stretch(tmp_path: Path) -> None:
    """The same manifest holds out the same frames after the recording's start is excluded."""
    rec = _write_group_recording(
        tmp_path / "R1" / "out" / "run.eqtraj",
        session_base=7000,
        n_ticks=180,
        hp_by_tick={t: 17 for t in range(60, 120)},
    )
    manifest = _write_manifest(
        tmp_path / "split.json",
        select=[{"recording": "R1", "start_sec": 13.0, "end_sec": 16.0}],
        test=[{"recording": "R1", "start_sec": 6.0, "end_sec": 12.0}],
    )
    cfg = BCTrainConfig(device="cpu", split_file=str(manifest))
    for exclude in (False, True):
        if exclude:
            _exclude_ticks(rec, 0, 29)
        _, select_eps, test_eps = split_prepared_episodes_by_manifest(
            load_episodes_from_paths([rec], cfg)
        )
        # Both characters, the same six seconds, and nothing else.
        assert sorted((ep.key[0], ep.length) for ep in test_eps) == [(1, 60), (2, 60)]
        for ep in test_eps:
            hp = torch.from_numpy(ep.self_vec[:, 0])
            assert torch.all(torch.isclose(hp, torch.tensor(0.17), atol=1e-3))
        assert sorted((ep.key[0], ep.length) for ep in select_eps) == [(1, 30), (2, 30)]


def test_an_excluded_middle_does_not_make_two_fights(tmp_path: Path) -> None:
    rec = _write_group_recording(
        tmp_path / "F1" / "out" / "run.eqtraj",
        session_base=8000,
        n_ticks=180,
        fight_ticks=range(20, 141),
    )
    _exclude_ticks(rec, 50, 119)
    manifest = _write_manifest(
        tmp_path / "split.json",
        select=[{"recording": "F1", "start_sec": 8.0, "end_sec": 17.0}],
        test=[],
    )
    with pytest.raises(ValueError, match="cuts fight"):
        load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(manifest)))


def test_a_recording_gap_does_not_make_two_fights(tmp_path: Path) -> None:
    """A held-out stretch can't start at a gap in the middle of a fight."""
    rec = _write_group_recording(
        tmp_path / "F1" / "out" / "run.eqtraj",
        session_base=8000,
        n_ticks=180,
        fight_ticks=range(20, 141),
    )
    # Both characters write each tick, so 160 records precede second 8.
    sidecar = rec.with_name(rec.name + ".report.json")
    report = json.loads(sidecar.read_text(encoding="utf-8"))
    report.update(lost=2, gaps=[{"after_frames": 160, "lost": 2}])
    sidecar.write_text(json.dumps(report), encoding="utf-8")
    manifest = _write_manifest(
        tmp_path / "split.json",
        select=[{"recording": "F1", "start_sec": 8.0, "end_sec": 17.0}],
        test=[],
    )
    with pytest.raises(ValueError, match="cuts fight"):
        load_episodes_from_paths([rec], BCTrainConfig(device="cpu", split_file=str(manifest)))


def test_a_stretch_must_end_within_the_recording(tmp_path: Path) -> None:
    rec = _write_group_recording(
        tmp_path / "R1" / "out" / "run.eqtraj", session_base=9000, n_ticks=100
    )
    for end_sec, fits in ((10.0, True), (100.0, False)):
        manifest = _write_manifest(
            tmp_path / "split.json",
            select=[{"recording": "R1", "start_sec": 5.0, "end_sec": end_sec}],
            test=[],
        )
        cfg = BCTrainConfig(device="cpu", split_file=str(manifest))
        if fits:
            assert load_episodes_from_paths([rec], cfg)
        else:
            with pytest.raises(ValueError, match="ends after the recording"):
                load_episodes_from_paths([rec], cfg)
