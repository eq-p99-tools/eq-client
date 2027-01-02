"""Unit and integration tests for Stage 1 BC and Stage 2 DAgger (`train_bc.py`)."""

from __future__ import annotations

import dataclasses
import json
import logging
import re
from pathlib import Path

import pytest
import torch

from eq_agent_trainer.constants import OBS_SCHEMA_VERSION, OBSERVATION_REVISION
from eq_agent_trainer.contract import (
    AgentEvent,
    AgentIntent,
    CampFilter,
    CombatIntent,
    LocomotionIntent,
    TargetAction,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.dataset import (
    RecordingExclusion,
    RecordingExclusions,
    RecordingReport,
    apply_recording_exclusions,
    check_recording_self_velocity_consistency,
    check_recording_stuck_safety,
    check_recording_velocity_sanity,
    inspect_recording,
    read_eqtraj_checked,
    read_eqtraj_header,
    read_recording_exclusions,
    read_recording_report,
    recording_exclude_path,
    recording_report_path,
    write_eqtraj,
    write_recording_exclusions,
    write_recording_report,
)
from eq_agent_trainer.eval_arena import _load_trial_kpis
from eq_agent_trainer.featurizer import FeaturizerConfig, featurize_observation
from eq_agent_trainer.ipc_server import load_engine_from_checkpoint
from eq_agent_trainer.model import (
    TacticalPolicyNet,
    unpack_policy_checkpoint,
    unpack_policy_checkpoint_metadata,
)
from eq_agent_trainer.train_bc import (
    HEAD_NAMES,
    TAUNT_ABILITY_LABEL,
    ActionClassMetrics,
    BCEvalMetrics,
    BCTrainConfig,
    EpisodeActionPredictions,
    _aggregate_stats,
    build_arg_parser,
    build_window_index,
    collate_windows,
    compute_bc_chunk_loss,
    compute_exact_action_metrics,
    compute_tolerant_action_metrics,
    format_action_metrics_comparison,
    is_permitted_opponent,
    load_episodes_from_paths,
    match_events_within_tolerance,
    predict_simple_baseline_tick,
    prepare_episode,
    source_loss_weight,
    summarize_dataset_action_counts,
    train_bc,
)
from tests.synthetic_fixtures import make_solo_obs

REPO_ROOT = Path(__file__).resolve().parents[3]


def _write_clean_eqtraj(
    path: Path,
    header: TrajectoryFileHeader,
    frames: list[TrajectoryFrame],
) -> None:
    """Write a `.eqtraj` file together with a matching clean `.report.json` sidecar."""
    n = write_eqtraj(path, header, frames)
    write_recording_report(
        path,
        RecordingReport(
            frames=n,
            bytes=path.stat().st_size,
            lost=0,
            error=None,
            observation_revision=OBSERVATION_REVISION,
        ),
    )


def _make_episode_frames(
    episode_id: int,
    length: int,
    *,
    model_prefix: int = 0,
    takeover_after_prefix: bool = False,
    fallback_ticks: set[int] | None = None,
) -> list[TrajectoryFrame]:
    fb = fallback_ticks or set()
    frames: list[TrajectoryFrame] = []
    for t in range(length):
        if t < model_prefix:
            src = TrajectorySource(kind="Model", model_id="bc_v1")
        elif takeover_after_prefix:
            src = TrajectorySource(kind="HumanTakeover")
        else:
            src = TrajectorySource(kind="Heuristic" if episode_id % 2 == 0 else "Human")

        raw_obs = make_solo_obs(tick_ms=1000 + t * 100, auto_attack_on=(t % 2 == 1))
        obs = dataclasses.replace(
            raw_obs,
            self_state=dataclasses.replace(
                raw_obs.self_state,
                pos=(10.0 + 0.3 * t, 20.0 + 0.4 * t, 0.0),
            ),
            goal=dataclasses.replace(
                raw_obs.goal,
                camp_filter=CampFilter(
                    allow_neutral=raw_obs.goal.camp_filter.allow_neutral,
                    max_con_color=raw_obs.goal.camp_filter.max_con_color,
                ),
            ),
        )
        if t % 4 == 0:
            intent = AgentIntent(
                locomotion=LocomotionIntent(kind="Steer", forward=0.8, strafe=0.0, turn=0.1),
                combat=CombatIntent(auto_attack=(t % 2 == 0), ability=None),
            )
            applied = (0.8, 0.0, 0.1)
        elif t % 4 == 1:
            intent = AgentIntent(
                locomotion=LocomotionIntent(kind="FaceHeading", heading=64.0),
                combat=CombatIntent(ability="Taunt"),
            )
            applied = (0.0, 0.0, -0.3)
        else:
            intent = AgentIntent(
                locomotion=LocomotionIntent(kind="Idle"),
                combat=CombatIntent(),
            )
            applied = (0.0, 0.0, 0.0)

        frames.append(
            TrajectoryFrame(
                schema_version=OBS_SCHEMA_VERSION,
                agent_id=0,
                session_id=100 + episode_id,
                control_epoch=1,
                episode_id=episode_id,
                tick_id=t,
                episode_reset=(t == 0),
                recurrent_reset=(t == 0),
                fallback_tick=(t in fb),
                source=src,
                obs=obs,
                intent=intent,
                applied_steer=applied,
            )
        )
    return frames


def test_model_and_fallback_frames_have_zero_loss_and_model_prefix_warms_gru() -> None:
    """`Model` frames never produce supervised loss, yet still warm GRU state before takeover."""
    cfg = BCTrainConfig(burn_in=4, train_len=4, device="cpu", use_bf16=False)
    model = TacticalPolicyNet()

    # 1. Pure Model episode -> strictly 0.0 loss and zero gradients on every parameter
    model_only_frames = _make_episode_frames(1, 8, model_prefix=8)
    assert all(source_loss_weight(f, cfg) == 0.0 for f in model_only_frames)
    ep_model_only = prepare_episode((0, 101, 1), model_only_frames, cfg)
    batch_zero = collate_windows([ep_model_only], [(0, 4)], burn_in=4, train_len=4)
    loss_zero, stats_zero = compute_bc_chunk_loss(model, batch_zero, cfg)
    assert float(loss_zero.item()) == 0.0
    assert stats_zero["supervised_steps"] == 0
    loss_zero.backward()
    for p in model.parameters():
        if p.grad is not None:
            assert float(p.grad.abs().max().item()) == 0.0

    # 2. DAgger episode: 4 Model warm-up frames + 4 HumanTakeover frames
    # Changing the Model prefix observations must alter the warmed GRU hidden state & suffix loss!
    dagger_frames = _make_episode_frames(2, 8, model_prefix=4, takeover_after_prefix=True)
    ep_dagger = prepare_episode((0, 102, 2), dagger_frames, cfg)

    alt_frames = list(dagger_frames)
    for t in range(4):
        alt_obs = dataclasses.replace(
            alt_frames[t].obs,
            self_state=dataclasses.replace(
                alt_frames[t].obs.self_state, hp_pct=15, stuck=True, vel=(25.0, -25.0, 0.0)
            ),
        )
        alt_frames[t] = dataclasses.replace(alt_frames[t], obs=alt_obs)
    ep_dagger_alt = prepare_episode((0, 102, 2), alt_frames, cfg)

    model.zero_grad()
    loss_a, st_a = compute_bc_chunk_loss(
        model, collate_windows([ep_dagger], [(0, 4)], burn_in=4, train_len=4), cfg
    )
    loss_b, st_b = compute_bc_chunk_loss(
        model, collate_windows([ep_dagger_alt], [(0, 4)], burn_in=4, train_len=4), cfg
    )
    assert st_a["supervised_steps"] == 4
    assert st_b["supervised_steps"] == 4
    assert float(loss_a.item()) > 0.0
    assert not torch.isclose(loss_a, loss_b)

    # 3. Fallback tick has strictly 0.0 loss weight
    fb_frames = _make_episode_frames(3, 4, fallback_ticks={1, 3})
    assert source_loss_weight(fb_frames[0], cfg) > 0.0
    assert source_loss_weight(fb_frames[1], cfg) == 0.0
    assert source_loss_weight(fb_frames[3], cfg) == 0.0


def test_masked_human_actions_dropped_and_counted_per_head_without_nan() -> None:
    """Mask-forbidden human labels produce zero NaN and increment per-head counters."""
    cfg = BCTrainConfig(burn_in=2, train_len=4, device="cpu", use_bf16=False)
    raw_obs = make_solo_obs(tick_ms=1000, auto_attack_on=True)
    obs_atk_on = dataclasses.replace(
        raw_obs,
        goal=dataclasses.replace(raw_obs.goal, camp_filter=CampFilter()),
    )
    # Deliberately trigger mask violations on 3 heads in Human frames:
    # - posture="Sit" while auto_attack_on=True & is_hitting_me=True -> MASKED!
    # - target=Clear + auto_attack=True -> AttackOn MASKED by target-mutation barrier!
    # - ability="FlyingKick" (on cooldown, ready=False) -> MASKED!
    bad_human_frame = TrajectoryFrame(
        schema_version=OBS_SCHEMA_VERSION,
        agent_id=0,
        session_id=200,
        control_epoch=1,
        episode_id=1,
        tick_id=0,
        episode_reset=True,
        recurrent_reset=True,
        fallback_tick=False,
        source=TrajectorySource(kind="Human"),
        obs=obs_atk_on,
        intent=AgentIntent(
            locomotion=LocomotionIntent(kind="Idle"),
            combat=CombatIntent(
                target=TargetAction(kind="Clear"),
                auto_attack=True,
                ability="FlyingKick",
                posture="Sit",
            ),
        ),
        applied_steer=(0.0, 0.0, 0.0),
    )
    frames = [
        dataclasses.replace(bad_human_frame, tick_id=t, episode_reset=(t == 0)) for t in range(4)
    ]
    ep = prepare_episode((0, 200, 1), frames, cfg)
    batch = collate_windows([ep], [(0, 0)], burn_in=2, train_len=4)

    model = TacticalPolicyNet()
    loss, stats = compute_bc_chunk_loss(model, batch, cfg)
    assert torch.isfinite(loss).item()
    loss.backward()
    assert all(
        p.grad is None or bool(torch.isfinite(p.grad).all().item()) for p in model.parameters()
    )
    assert stats["masked_human"]["auto_attack"] == 4
    assert stats["masked_human"]["ability"] == 4
    assert stats["masked_human"]["posture"] == 4
    assert stats["masked_human"]["target_ptr"] == 0
    assert stats["masked_human"]["locomotion_mode"] == 0


def test_windows_stay_strictly_within_episode_boundaries() -> None:
    """`32 + 64` window builder never crosses episodes and skips pure-Model episodes."""
    cfg = BCTrainConfig(burn_in=32, train_len=64, window_stride=32, device="cpu", use_bf16=False)
    ep1 = prepare_episode((0, 1, 1), _make_episode_frames(1, 100), cfg)
    ep2 = prepare_episode((0, 2, 2), _make_episode_frames(2, 100, model_prefix=100), cfg)
    ep3 = prepare_episode((0, 3, 3), _make_episode_frames(3, 40), cfg)

    windows = build_window_index([ep1, ep2, ep3], burn_in=32, train_len=64, stride=32)
    ep_indices = {ep_idx for ep_idx, _ in windows}
    assert 0 in ep_indices
    assert 1 not in ep_indices  # pure-Model episode excluded from supervised windows
    assert 2 in ep_indices

    batch = collate_windows([ep1, ep2, ep3], windows, burn_in=32, train_len=64)
    assert batch.self_vec.shape[1] == 32 + 64
    # Short episode (len=40) right-pads slots [32+40 : 32+64] with valid_step=False & weight=0
    short_b = [i for i, (ep_idx, _) in enumerate(windows) if ep_idx == 2][0]
    assert not bool(batch.valid_step[short_b, 32 + 40 :].any().item())
    assert float(batch.sample_weight[short_b, 32 + 40 :].sum().item()) == 0.0


def test_end_to_end_bc_and_dagger_training_with_episode_split_and_safe_checkpoint(
    tmp_path: Path,
) -> None:
    """Train Stage 1 BC + warm-start Stage 2 DAgger, verifying episode split and `weights_only`."""
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=True,
        debug_text_included=False,
        host_kind="Graphical",
    )
    all_frames: list[TrajectoryFrame] = []
    for ep_id in range(1, 11):
        all_frames.extend(
            _make_episode_frames(
                ep_id,
                24,
                model_prefix=4 if ep_id % 2 == 0 or ep_id == 1 else 0,
                takeover_after_prefix=(ep_id == 1),
            )
        )

    traj_path = tmp_path / "train_mix.eqtraj"
    _write_clean_eqtraj(traj_path, header, all_frames)

    # Stage 1 BC (episode-level 90/10 split -> 9 train, 1 val)
    bc_dir = tmp_path / "runs" / "stage1_bc"
    cfg = BCTrainConfig(
        burn_in=4,
        train_len=8,
        window_stride=8,
        batch_size=8,
        epochs=4,
        lr=1e-3,
        val_fraction=0.1,
        device="cuda" if torch.cuda.is_available() else "cpu",
        policy_version=1,
        enable_tensorboard=True,
    )
    res1 = train_bc([traj_path], bc_dir, cfg)
    assert res1.train_episodes == 9
    assert res1.val_episodes == 1
    assert res1.best_checkpoint.is_file()
    assert (bc_dir / "config.json").is_file()
    assert (bc_dir / "featurizer_config.json").is_file()
    assert (bc_dir / "tb").is_dir()
    assert isinstance(res1.best_val_metrics, BCEvalMetrics)
    assert res1.final_train_metrics.loss > 0.0

    # Verify checkpoint loads safely with weights_only=True and stores policy_version=1
    raw_ckpt = torch.load(res1.best_checkpoint, map_location="cpu", weights_only=True)
    _, ver = unpack_policy_checkpoint(raw_ckpt)
    assert ver == 1

    # Stage 2 DAgger warm-started from Stage 1 checkpoint
    dagger_dir = tmp_path / "runs" / "stage2_dagger"
    res2 = train_bc(
        [traj_path],
        dagger_dir,
        dataclasses.replace(cfg, epochs=2, policy_version=2, enable_tensorboard=False),
        init_checkpoint=res1.best_checkpoint,
    )
    raw_ckpt2 = torch.load(res2.best_checkpoint, map_location="cpu", weights_only=True)
    _, ver2 = unpack_policy_checkpoint(raw_ckpt2)
    assert ver2 == 2


def test_self_died_frame_has_zero_bc_loss_weight() -> None:
    """A closing `SelfDied` frame with default intent receives weight 0.0 even if Human/Takeover."""
    cfg = BCTrainConfig(burn_in=2, train_len=4, device="cpu", use_bf16=False)
    frames = _make_episode_frames(1, 6, model_prefix=0)
    died_human = dataclasses.replace(
        frames[-1],
        source=TrajectorySource(kind="Human"),
        obs=dataclasses.replace(frames[-1].obs, events=(AgentEvent(kind="SelfDied"),)),
    )
    died_takeover = dataclasses.replace(died_human, source=TrajectorySource(kind="HumanTakeover"))
    assert source_loss_weight(died_human, cfg) == 0.0
    assert source_loss_weight(died_takeover, cfg) == 0.0

    # An episode whose supervised suffix is ONLY SelfDied frames produces zero gradient/loss
    all_died = [
        dataclasses.replace(
            f,
            source=TrajectorySource(kind="HumanTakeover"),
            obs=dataclasses.replace(f.obs, events=(AgentEvent(kind="SelfDied"),)),
        )
        for f in frames
    ]
    ep = prepare_episode((0, 99, 1), all_died, cfg)
    assert float(ep.sample_weight.sum()) == 0.0
    assert build_window_index([ep], burn_in=2, train_len=4, stride=2) == []


def test_dagger_inherits_checkpoint_featurizer_config_and_increments_policy_version(
    tmp_path: Path,
) -> None:
    """DAgger inherits custom `FeaturizerConfig` from `--init-checkpoint` and bumps version + 1."""
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Graphical",
    )
    all_frames: list[TrajectoryFrame] = []
    for ep_id in range(1, 5):
        all_frames.extend(_make_episode_frames(ep_id, 16, model_prefix=2 if ep_id % 2 == 0 else 0))
    traj_path = tmp_path / "dagger_data.eqtraj"
    _write_clean_eqtraj(traj_path, header, all_frames)

    custom_fcfg = FeaturizerConfig(dist_scale=123.0, vel_scale=9.5, dmg_log_scale=3.0)
    stage1_cfg = BCTrainConfig(
        burn_in=2,
        train_len=4,
        window_stride=4,
        batch_size=4,
        epochs=1,
        val_fraction=0.25,
        device="cpu",
        policy_version=4,
        enable_tensorboard=False,
    )
    res1 = train_bc(
        [traj_path],
        tmp_path / "stage1",
        stage1_cfg,
        featurizer_config=custom_fcfg,
    )
    raw1 = torch.load(res1.best_checkpoint, map_location="cpu", weights_only=True)
    _, ver1, fcfg1 = unpack_policy_checkpoint_metadata(raw1)
    assert ver1 == 4
    assert fcfg1 == custom_fcfg

    # Warm-start Stage 2 DAgger without passing featurizer_config or policy_version
    dagger_cfg = BCTrainConfig(
        burn_in=2,
        train_len=4,
        window_stride=4,
        batch_size=4,
        epochs=1,
        val_fraction=0.25,
        device="cpu",
        enable_tensorboard=False,
    )
    res2 = train_bc(
        [traj_path],
        tmp_path / "stage2",
        dagger_cfg,
        init_checkpoint=res1.best_checkpoint,
    )
    raw2 = torch.load(res2.best_checkpoint, map_location="cpu", weights_only=True)
    _, ver2, fcfg2 = unpack_policy_checkpoint_metadata(raw2)
    assert ver2 == 5
    assert fcfg2 == custom_fcfg
    assert FeaturizerConfig.load_json(tmp_path / "stage2" / "featurizer_config.json") == custom_fcfg

    # Explicitly passing a conflicting FeaturizerConfig with init_checkpoint is refused
    with pytest.raises(ValueError, match="featurizer_config"):
        train_bc(
            [traj_path],
            tmp_path / "stage2_bad",
            dagger_cfg,
            featurizer_config=FeaturizerConfig(dist_scale=50.0),
            init_checkpoint=res1.best_checkpoint,
        )


def test_training_loader_enforces_privacy_and_tick_continuity(tmp_path: Path) -> None:
    """`load_episodes_from_paths` and `prepare_episode` reject debug/text/gap inputs."""
    cfg = BCTrainConfig(burn_in=2, train_len=4, device="cpu", use_bf16=False)
    clean_header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    clean_frames = _make_episode_frames(1, 4, model_prefix=1)
    secret = "SECRET_CLI_OR_PLAYER_42"

    # 1. debug_text_included=True refused for training, still readable diagnostically
    debug_path = tmp_path / "debug.eqtraj"
    write_eqtraj(
        debug_path, dataclasses.replace(clean_header, debug_text_included=True), clean_frames
    )
    assert len(read_eqtraj_checked(debug_path).frames) == 4
    with pytest.raises(ValueError, match="debug_text_included"):
        load_episodes_from_paths([debug_path], cfg)

    # 2. Non-empty CampFilter allowed_names refused without echoing secret
    camp_path = tmp_path / "camp.eqtraj"
    camp_bad = list(clean_frames)
    camp_bad[0] = dataclasses.replace(
        camp_bad[0],
        obs=dataclasses.replace(
            camp_bad[0].obs,
            goal=dataclasses.replace(
                camp_bad[0].obs.goal,
                camp_filter=CampFilter(allowed_names=(secret,)),
            ),
        ),
    )
    write_eqtraj(camp_path, clean_header, camp_bad)
    assert len(read_eqtraj_checked(camp_path).frames) == 4
    with pytest.raises(ValueError, match="allowed_names") as exc_camp:
        load_episodes_from_paths([camp_path], cfg)
    assert secret not in str(exc_camp.value)

    # 3. Unstripped name even on a Model warm-up frame is refused without echoing secret
    target_path = tmp_path / "target_name.eqtraj"
    target_bad = list(clean_frames)
    assert target_bad[0].obs.target is not None
    target_bad[0] = dataclasses.replace(
        target_bad[0],
        obs=dataclasses.replace(
            target_bad[0].obs,
            target=dataclasses.replace(target_bad[0].obs.target, name=secret),
        ),
    )
    write_eqtraj(target_path, clean_header, target_bad)
    with pytest.raises(ValueError, match="obs.target.name") as exc_target:
        load_episodes_from_paths([target_path], cfg)
    assert secret not in str(exc_target.value)

    # 4. tick_id gap refused by load_episodes_from_paths, allowed by diagnostic read
    gap_path = tmp_path / "gap.eqtraj"
    gap_frames = [
        dataclasses.replace(clean_frames[0], tick_id=0),
        dataclasses.replace(clean_frames[1], tick_id=1),
        dataclasses.replace(clean_frames[2], tick_id=3),
    ]
    _write_clean_eqtraj(gap_path, clean_header, gap_frames)
    assert len(read_eqtraj_checked(gap_path).frames) == 3
    with pytest.raises(ValueError, match="Non-contiguous tick_id"):
        load_episodes_from_paths([gap_path], cfg)

    # 5. Direct prepare_episode enforces gap, ordering, and privacy checks too
    with pytest.raises(ValueError, match="Non-contiguous tick_id"):
        prepare_episode((0, 101, 1), gap_frames, cfg)
    out_of_order = [clean_frames[0], clean_frames[2], clean_frames[1]]
    with pytest.raises(ValueError, match="Non-contiguous tick_id"):
        prepare_episode((0, 101, 1), out_of_order, cfg)
    excl_bad = [
        dataclasses.replace(
            clean_frames[0],
            obs=dataclasses.replace(
                clean_frames[0].obs,
                goal=dataclasses.replace(
                    clean_frames[0].obs.goal,
                    camp_filter=CampFilter(excluded_names=(secret,)),
                ),
            ),
        )
    ]
    with pytest.raises(ValueError, match="excluded_names") as exc_excl:
        prepare_episode((0, 101, 1), excl_bad, cfg)
    assert secret not in str(exc_excl.value)


def _make_sourced_episode(
    *,
    agent_id: int,
    session_id: int,
    episode_id: int,
    sources: list[TrajectorySource],
) -> list[TrajectoryFrame]:
    base = _make_episode_frames(episode_id, len(sources), model_prefix=0)
    return [
        dataclasses.replace(
            f,
            agent_id=agent_id,
            session_id=session_id,
            episode_id=episode_id,
            tick_id=t,
            episode_reset=(t == 0),
            recurrent_reset=(t == 0),
            source=src,
        )
        for t, (f, src) in enumerate(zip(base, sources, strict=True))
    ]


def test_pause_filtering_excludes_pre_arm_and_headless_human_while_keeping_recording_only(
    tmp_path: Path,
) -> None:
    """Exclude `Human` in mixed sessions & `Headless`; keep recording-only `Graphical`."""
    cfg = BCTrainConfig(burn_in=2, train_len=4, device="cpu", use_bf16=False)
    h_src = TrajectorySource(kind="Human")
    ht_src = TrajectorySource(kind="HumanTakeover")
    heur_src = TrajectorySource(kind="Heuristic")
    mod_src = TrajectorySource(kind="Model", model_id="bc_v1")

    # 1. Graphical file with two sessions:
    #    - Session 10 (recording-only): ONLY Human frames -> kept at human_weight (3.0)
    #    - Session 20 (mixed): ep 1 is pure pre-arm Human (omitted), ep 2 has pre-arm Human
    #      ticks (weight 0.0, is_human=False) followed by Heuristic + Model + HumanTakeover
    g_header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Graphical",
    )
    g_frames = [
        *_make_sourced_episode(agent_id=0, session_id=10, episode_id=1, sources=[h_src] * 4),
        *_make_sourced_episode(agent_id=0, session_id=20, episode_id=1, sources=[h_src] * 4),
        *_make_sourced_episode(
            agent_id=0,
            session_id=20,
            episode_id=2,
            sources=[h_src, h_src, heur_src, mod_src, ht_src, ht_src],
        ),
    ]
    g_path = tmp_path / "graphical_mix.eqtraj"
    _write_clean_eqtraj(g_path, g_header, g_frames)

    g_eps = {ep.key: ep for ep in load_episodes_from_paths([g_path], cfg)}
    # Recording-only session 10 stays in with full human_weight
    assert (0, 10, 1) in g_eps
    ep10 = g_eps[(0, 10, 1)]
    assert ep10.sample_weight.tolist() == pytest.approx([cfg.human_weight] * 4)
    assert ep10.is_human.tolist() == [True, True, True, True]

    # Mixed session 20 omits pure pre-arm Human episode 1, keeps episode 2 with Human ticks zeroed
    assert (0, 20, 1) not in g_eps
    assert (0, 20, 2) in g_eps
    ep20 = g_eps[(0, 20, 2)]
    assert ep20.sample_weight.tolist() == pytest.approx(
        [0.0, 0.0, cfg.heuristic_weight, 0.0, cfg.human_takeover_weight, cfg.human_takeover_weight]
    )
    assert ep20.is_human.tolist() == [False, False, False, False, True, True]

    # 2. Headless file: Human frames ALWAYS excluded even in a Human-only session
    hl_header = dataclasses.replace(g_header, host_kind="Headless")
    hl_frames = [
        *_make_sourced_episode(agent_id=1, session_id=30, episode_id=1, sources=[h_src] * 4),
        *_make_sourced_episode(
            agent_id=1, session_id=40, episode_id=1, sources=[h_src, heur_src, heur_src, ht_src]
        ),
    ]
    hl_path = tmp_path / "headless_mix.eqtraj"
    _write_clean_eqtraj(hl_path, hl_header, hl_frames)

    hl_eps = {ep.key: ep for ep in load_episodes_from_paths([hl_path], cfg)}
    assert (1, 30, 1) not in hl_eps  # Human-only headless episode excluded
    assert (1, 40, 1) in hl_eps
    ep40 = hl_eps[(1, 40, 1)]
    assert ep40.sample_weight.tolist() == pytest.approx(
        [0.0, cfg.heuristic_weight, cfg.heuristic_weight, cfg.human_takeover_weight]
    )
    assert ep40.is_human.tolist() == [False, False, False, True]


def _gap_recording(
    path: Path, records: list[TrajectoryFrame], offsets: list[int], **overrides: object
) -> None:
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=True,
        debug_text_included=False,
        host_kind="Headless",
    )
    _write_clean_eqtraj(path, header, records)
    sidecar = recording_report_path(path)
    raw = json.loads(sidecar.read_text(encoding="utf-8"))
    raw["gaps"] = [{"after_frames": offset, "lost": 3} for offset in offsets]
    raw["lost"] = 3 * len(offsets)
    raw.update(overrides)
    sidecar.write_text(json.dumps(raw), encoding="utf-8")


def _slot(slot: int, episode: int = 1, length: int = 4) -> list[TrajectoryFrame]:
    return _make_sourced_episode(
        agent_id=slot,
        session_id=11,
        episode_id=episode,
        sources=[TrajectorySource(kind="Heuristic")] * length,
    )


def test_gap_exactly_between_earlier_episodes(tmp_path: Path) -> None:
    path = tmp_path / "between.eqtraj"
    frames = _slot(1) + _slot(1, 2) + _slot(1, 3)
    # The recorder may have lost the transition, including the reset itself.
    frames[4] = dataclasses.replace(frames[4], episode_reset=False, recurrent_reset=False)
    _gap_recording(path, frames, [4])
    episodes = load_episodes_from_paths([path], BCTrainConfig(device="cpu"))
    assert episodes[0].truncated and not episodes[0].terminated
    assert episodes[1].recurrent_reset[0]
    assert [(ep.key[2], ep.length) for ep in episodes] == [(1, 4), (2, 4), (3, 4)]
    assert [ep.cut_by_gap for ep in episodes] == [True, False, False]
    assert inspect_recording(path)["clean"]


def test_gap_splits_all_slots_before_tick_checks_and_exclusions(tmp_path: Path) -> None:
    path = tmp_path / "group.eqtraj"
    a, b = _slot(1), _slot(2)
    frames = [a[0], b[0], a[1], b[1], a[3], b[2], b[3]]
    frames[:2] = [
        dataclasses.replace(f, episode_reset=False, recurrent_reset=False) for f in frames[:2]
    ]
    _gap_recording(path, frames, [0, 4, 7])
    episodes = load_episodes_from_paths([path], BCTrainConfig(device="cpu"))
    assert [(ep.key[0], ep.segment_index, ep.length) for ep in episodes] == [
        (1, 0, 2),
        (1, 1, 1),
        (2, 0, 2),
        (2, 1, 2),
    ]
    assert all(ep.recurrent_reset[0] for ep in episodes)
    assert all(ep.cut_by_gap for ep in episodes)
    assert episodes[0].split_unit == episodes[1].split_unit
    report = read_recording_report(path)
    assert report is not None
    assert report.to_dict()["gaps"] == [{"after_frames": offset, "lost": 3} for offset in (0, 4, 7)]
    write_recording_exclusions(
        path,
        RecordingExclusions(
            exclusions=(RecordingExclusion(slot=2, from_frame=1, to_frame=1, reason="test"),)
        ),
    )
    info = inspect_recording(path)
    assert [seg["frames"] for seg in info["segments"]] == [2, 1, 1, 2]
    assert info["frames_excluded"] == 1
    slots = info["self_velocity_consistency"]["slots"]
    assert [s["transitions_checked"] for s in slots] == [1, 1]


def test_gap_splits_fights_and_stuck_runs(tmp_path: Path) -> None:
    path = tmp_path / "fight.eqtraj"
    frames = []
    for frame in _slot(1):
        obs = frame.obs
        attackers = tuple(
            dataclasses.replace(obs.target, spawn_id=i, is_hitting_me=True) for i in range(4, 8)
        )
        obs = dataclasses.replace(
            obs,
            nearby=attackers,
            self_state=dataclasses.replace(obs.self_state, stuck=True),
            goal=dataclasses.replace(obs.goal, role="MainTank"),
        )
        frames.append(dataclasses.replace(frame, obs=obs))
    _gap_recording(path, frames, [2])
    report = inspect_recording(path)
    assert report["stuck_before_exclusions"]["slots"][0]["max_stuck_run_sec"] == 0.2
    value = report["training_value"]
    assert value["file"]["fights_with_4plus_attackers"] == 2
    assert value["by_character"][0]["fights_with_4plus_attackers"] == 2


def test_gap_blocks_tank_target_matching_within_sync_window(tmp_path: Path) -> None:
    path = tmp_path / "tank.eqtraj"
    tank = _slot(1)[0]
    tank = dataclasses.replace(
        tank,
        obs=dataclasses.replace(tank.obs, goal=dataclasses.replace(tank.obs.goal, role="MainTank")),
    )
    helper = _slot(2)
    _gap_recording(path, [tank, helper[0], helper[1]], [2])
    episodes = load_episodes_from_paths([path], BCTrainConfig(device="cpu"))
    assert len(episodes) == 3
    assert episodes[1].target_tank_entity_slot[0] >= 0
    assert episodes[2].target_tank_entity_slot[0] == -1


@pytest.mark.parametrize("legacy", [True, False])
def test_evaluation_cannot_score_a_trial_across_gaps(tmp_path: Path, legacy: bool) -> None:
    path = tmp_path / "arena.eqtraj"
    _gap_recording(path, _slot(1), [2])
    with pytest.raises(ValueError, match="gap"):
        _load_trial_kpis(path, allow_legacy_recordings=legacy)


def test_multiple_gap_offsets_count_written_frames_only(tmp_path: Path) -> None:
    path = tmp_path / "multi.eqtraj"
    frames = _slot(1, length=7)
    _gap_recording(path, frames, [2, 5])
    episodes = load_episodes_from_paths([path], BCTrainConfig(device="cpu"))
    assert [ep.length for ep in episodes] == [2, 3, 2]
    assert [ep.cut_by_gap for ep in episodes] == [True, True, False]
    assert [ep.segment_index for ep in episodes] == [0, 1, 2]
    assert all(ep.recurrent_reset[0] for ep in episodes)
    frames[3] = dataclasses.replace(frames[3], tick_id=8)
    _gap_recording(path, frames, [2, 5])
    with pytest.raises(ValueError, match="Non-contiguous"):
        load_episodes_from_paths([path], BCTrainConfig(device="cpu"))


@pytest.mark.parametrize("legacy", [False, True])
@pytest.mark.parametrize(
    "override",
    [
        {"lost": 2},
        {"lost": 5},
        {"error": "io", "lost": 2},
        {"error": "io", "frames": 13},
        {"bytes": 1},
        {"frames": 11},
        {"gaps": None},
        {"gaps": []},
        {"gaps": [1]},
        {"gaps": [{"lost": 3}]},
        {"gaps": [{"after_frames": 13, "lost": 3}]},
        {"gaps": [{"after_frames": -1, "lost": 3}]},
        {"gaps": [{"after_frames": True, "lost": 3}]},
        {"gaps": [{"after_frames": 1, "lost": True}], "lost": 1},
        {"gaps": [{"after_frames": 1, "lost": 0}], "lost": 0},
        {"gaps": [{"after_frames": 3, "lost": 1}, {"after_frames": 3, "lost": 2}]},
        {"gaps": [{"after_frames": 5, "lost": 1}, {"after_frames": 4, "lost": 2}]},
    ],
)
def test_invalid_gaps_never_fall_back_to_tail_recovery(
    tmp_path: Path, legacy: bool, override: dict[str, object]
) -> None:
    path = tmp_path / "invalid.eqtraj"
    _gap_recording(path, _slot(1) + _slot(1, 2) + _slot(1, 3), [2], **override)
    with pytest.raises(ValueError, match="gap"):
        load_episodes_from_paths(
            [path], BCTrainConfig(device="cpu", allow_legacy_recordings=legacy)
        )


@pytest.mark.parametrize("lost, partial", [(3, False), (5, False), (3, True), (5, True)])
def test_gap_survives_incomplete_tail_recovery(
    tmp_path: Path, caplog: pytest.LogCaptureFixture, lost: int, partial: bool
) -> None:
    path = tmp_path / "error.eqtraj"
    _gap_recording(path, _slot(1) + _slot(1, 2), [2], error="io", lost=lost)
    if partial:
        tail = tmp_path / "tail.eqtraj"
        _gap_recording(tail, _slot(1, 2, length=1), [])
        with tail.open("rb") as stream:
            read_eqtraj_header(stream)
            frame = stream.read()
        with path.open("ab") as stream:
            stream.write(frame[: len(frame) // 2])
        assert read_eqtraj_checked(path).truncated
    episodes = load_episodes_from_paths([path], BCTrainConfig(device="cpu"))
    assert "Incomplete recording" in caplog.text and "error='io'" in caplog.text
    assert [(ep.key[2], ep.length) for ep in episodes] == [(1, 2), (1, 2)]
    assert episodes[1].recurrent_reset[0]


def test_gap_recovery_accepts_extra_complete_frames(tmp_path: Path) -> None:
    path = tmp_path / "extra.eqtraj"
    _gap_recording(path, _slot(1) + _slot(1, 2), [2], error="io", frames=7)
    episodes = load_episodes_from_paths([path], BCTrainConfig(device="cpu"))
    assert [(ep.key[2], ep.length) for ep in episodes] == [(1, 2), (1, 2)]


def test_gap_recovery_requires_all_reported_bytes(tmp_path: Path) -> None:
    path = tmp_path / "short.eqtraj"
    _gap_recording(path, _slot(1) + _slot(1, 2), [2], error="io", lost=5)
    # Keep all eight frames decodable so only the byte check can reject this file.
    report = read_recording_report(path)
    assert report is not None
    write_recording_report(path, dataclasses.replace(report, bytes=report.bytes + 1))
    with pytest.raises(ValueError, match="bytes mismatch"):
        load_episodes_from_paths([path], BCTrainConfig(device="cpu"))


def test_recording_report_sidecar_clean_loss_worker_crash_trailing_bytes_and_missing(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Sidecar checks keep complete files intact and recover earlier episodes on any mismatch."""
    cfg = BCTrainConfig(burn_in=2, train_len=4, device="cpu", use_bf16=False)
    heur_src = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    # Two sessions: A=(0, 100) has episodes 1, 2, 3; B=(1, 200) has episodes 1, 2
    all_frames = [
        *_make_sourced_episode(agent_id=0, session_id=100, episode_id=1, sources=[heur_src] * 4),
        *_make_sourced_episode(agent_id=0, session_id=100, episode_id=2, sources=[heur_src] * 4),
        *_make_sourced_episode(agent_id=0, session_id=100, episode_id=3, sources=[heur_src] * 4),
        *_make_sourced_episode(agent_id=1, session_id=200, episode_id=1, sources=[heur_src] * 4),
        *_make_sourced_episode(agent_id=1, session_id=200, episode_id=2, sources=[heur_src] * 4),
    ]
    all_keys = [(0, 100, 1), (0, 100, 2), (0, 100, 3), (1, 200, 1), (1, 200, 2)]
    recovered_keys = [(0, 100, 1), (0, 100, 2), (1, 200, 1)]

    # 1. Clean close sidecar -> all 5 episodes kept, no warnings
    clean_path = tmp_path / "clean.run.eqtraj"
    _write_clean_eqtraj(clean_path, header, all_frames)
    assert recording_report_path(clean_path).name == "clean.run.eqtraj.report.json"
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([clean_path], cfg)
    assert [ep.key for ep in eps] == all_keys
    assert not [r for r in caplog.records if r.levelno >= logging.WARNING]

    # 2. Lossy close (lost > 0, error="full") -> keep earlier episodes, drop last per session, warn
    loss_path = tmp_path / "loss.eqtraj"
    n_loss = write_eqtraj(loss_path, header, all_frames)
    write_recording_report(
        loss_path,
        RecordingReport(
            frames=n_loss,
            bytes=loss_path.stat().st_size,
            lost=2,
            error="full",
            observation_revision=OBSERVATION_REVISION,
        ),
    )
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([loss_path], cfg)
    assert [ep.key for ep in eps] == recovered_keys
    assert any("lost=2" in r.message and "full" in r.message for r in caplog.records)

    # 3. Worker crash (report says frames=0, bytes=0, error="worker" while file has valid frames)
    worker_path = tmp_path / "worker_crash.eqtraj"
    write_eqtraj(worker_path, header, all_frames)
    write_recording_report(
        worker_path,
        RecordingReport(
            frames=0,
            bytes=0,
            lost=len(all_frames),
            error="worker",
            observation_revision=OBSERVATION_REVISION,
        ),
    )
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([worker_path], cfg)
    assert [ep.key for ep in eps] == recovered_keys
    assert any("worker" in r.message and "bytes mismatch" in r.message for r in caplog.records)

    # 4. Failed write leaving trailing partial bytes after report.bytes (cannot truncate back)
    trailing_path = tmp_path / "trailing_half_frame.eqtraj"
    n_trail = write_eqtraj(trailing_path, header, all_frames)
    complete_size = trailing_path.stat().st_size
    with trailing_path.open("ab") as fh:
        # Length header claiming 200 bytes, but only 12 bytes written
        fh.write(b"\x00\x00\x00\xc8" + b"\xab" * 12)
    write_recording_report(
        trailing_path,
        RecordingReport(
            frames=n_trail,
            bytes=complete_size,
            lost=1,
            error="io",
            observation_revision=OBSERVATION_REVISION,
        ),
    )
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([trailing_path], cfg)
    assert [ep.key for ep in eps] == recovered_keys
    assert any("bytes mismatch" in r.message and "truncated" in r.message for r in caplog.records)

    # 5. Missing sidecar (e.g., crash before finish()) + mid-frame truncation:
    # Refused by default (cannot establish the observation revision); recoverable only with
    # explicit `allow_legacy_recordings=True`.
    missing_path = tmp_path / "missing_sidecar.eqtraj"
    write_eqtraj(missing_path, header, all_frames)
    raw = missing_path.read_bytes()
    missing_path.write_bytes(raw[:-7])  # cut off tail of final frame
    with pytest.raises(ValueError, match="missing report sidecar"):
        load_episodes_from_paths([missing_path], cfg)
    legacy_cfg = dataclasses.replace(cfg, allow_legacy_recordings=True)
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([missing_path], legacy_cfg)
    assert [ep.key for ep in eps] == recovered_keys
    assert any("missing report sidecar" in r.message for r in caplog.records)

    # 6. Corrupt JSON sidecar -> refused by default; recoverable with explicit opt-in
    corrupt_path = tmp_path / "corrupt_sidecar.eqtraj"
    write_eqtraj(corrupt_path, header, all_frames)
    recording_report_path(corrupt_path).write_text("{not valid json", encoding="utf-8")
    with pytest.raises(ValueError, match="invalid report sidecar"):
        load_episodes_from_paths([corrupt_path], cfg)
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([corrupt_path], legacy_cfg)
    assert [ep.key for ep in eps] == recovered_keys
    assert any("invalid report sidecar" in r.message for r in caplog.records)

    # 7. Isolated frames mismatch (lost=0, error=None, bytes match, frames off by 1)
    bad_frames_path = tmp_path / "bad_frames_count.eqtraj"
    n_bf = write_eqtraj(bad_frames_path, header, all_frames)
    write_recording_report(
        bad_frames_path,
        RecordingReport(
            frames=n_bf - 1,
            bytes=bad_frames_path.stat().st_size,
            lost=0,
            error=None,
            observation_revision=OBSERVATION_REVISION,
        ),
    )
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([bad_frames_path], cfg)
    assert [ep.key for ep in eps] == recovered_keys
    assert any("frames mismatch" in r.message for r in caplog.records)

    # 8. Isolated bytes mismatch (lost=0, error=None, frames match, bytes off by 1)
    bad_bytes_path = tmp_path / "bad_bytes_count.eqtraj"
    n_bb = write_eqtraj(bad_bytes_path, header, all_frames)
    write_recording_report(
        bad_bytes_path,
        RecordingReport(
            frames=n_bb,
            bytes=bad_bytes_path.stat().st_size - 1,
            lost=0,
            error=None,
            observation_revision=OBSERVATION_REVISION,
        ),
    )
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([bad_bytes_path], cfg)
    assert [ep.key for ep in eps] == recovered_keys
    assert any("bytes mismatch" in r.message for r in caplog.records)


def test_check_recording_velocity_sanity_branches() -> None:
    """Velocity sanity check catches all-zero NPC or self speeds without false positives."""
    # 1. Empty recording -> zero counts, no warnings
    empty = check_recording_velocity_sanity([], source="empty.eqtraj")
    assert empty.frames_checked == 0
    assert empty.npc_observations == 0
    assert empty.self_observations == 0
    assert empty.warnings == ()

    heur_src = TrajectorySource(kind="Heuristic")
    base_frames = _make_sourced_episode(
        agent_id=0, session_id=500, episode_id=1, sources=[heur_src] * 4
    )

    # 2. Normal frames: target (201) is also in nearby -> deduplicated to 2 NPCs/frame = 8 total
    clean = check_recording_velocity_sanity(base_frames, source="ok.eqtraj")
    assert clean.frames_checked == 4
    assert clean.npc_observations == 8
    assert clean.nonzero_npc_vel_observations == 4
    assert clean.self_observations == 4
    assert clean.nonzero_self_vel_observations == 4
    assert clean.warnings == ()

    # 3. All-zero NPC velocity (self still moving) -> NPC warning only
    zero_npc_frames = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                target=(
                    dataclasses.replace(f.obs.target, vel=(0.0, 0.0, 0.0))
                    if f.obs.target is not None
                    else None
                ),
                nearby=tuple(dataclasses.replace(a, vel=(0.0, 0.0, 0.0)) for a in f.obs.nearby),
            ),
        )
        for f in base_frames
    ]
    npc_warn = check_recording_velocity_sanity(zero_npc_frames, source="zero_npc.eqtraj")
    assert npc_warn.npc_observations == 8
    assert npc_warn.nonzero_npc_vel_observations == 0
    assert npc_warn.nonzero_self_vel_observations == 4
    assert len(npc_warn.warnings) == 1
    assert "NPC observations" in npc_warn.warnings[0]
    assert "zero_npc.eqtraj" in npc_warn.warnings[0]

    # 4. All-zero self velocity (NPCs still moving) -> self warning only
    zero_self_frames = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                self_state=dataclasses.replace(f.obs.self_state, vel=(0.0, 0.0, 0.0)),
            ),
        )
        for f in base_frames
    ]
    self_warn = check_recording_velocity_sanity(zero_self_frames, source="zero_self.eqtraj")
    assert self_warn.nonzero_npc_vel_observations == 4
    assert self_warn.nonzero_self_vel_observations == 0
    assert len(self_warn.warnings) == 1
    assert "self observations" in self_warn.warnings[0]

    # 5. Non-finite (NaN) NPC velocity must not count as a valid non-zero speed
    nan_npc_frames = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                target=(
                    dataclasses.replace(f.obs.target, vel=(float("nan"), 0.0, 0.0))
                    if f.obs.target is not None
                    else None
                ),
                nearby=tuple(
                    dataclasses.replace(a, vel=(float("nan"), 0.0, 0.0)) for a in f.obs.nearby
                ),
            ),
        )
        for f in base_frames
    ]
    nan_warn = check_recording_velocity_sanity(nan_npc_frames)
    assert nan_warn.nonzero_npc_vel_observations == 0
    assert any("NPC observations" in w for w in nan_warn.warnings)

    # 6. Non-NPC actors only (Players/Corpses with zero vel) -> no false NPC warning
    players_only = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                target=None,
                nearby=tuple(
                    dataclasses.replace(a, kind="Player", vel=(0.0, 0.0, 0.0)) for a in f.obs.nearby
                ),
            ),
        )
        for f in base_frames
    ]
    no_npc_warn = check_recording_velocity_sanity(players_only)
    assert no_npc_warn.npc_observations == 0
    assert no_npc_warn.warnings == ()

    # 7. NPC present only in obs.target (nearby empty) with zero vel -> still caught
    target_only_zero = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                target=(
                    dataclasses.replace(f.obs.target, vel=(0.0, 0.0, 0.0))
                    if f.obs.target is not None
                    else None
                ),
                nearby=(),
            ),
        )
        for f in base_frames
    ]
    tgt_warn = check_recording_velocity_sanity(target_only_zero)
    assert tgt_warn.npc_observations == 4
    assert any("NPC observations" in w for w in tgt_warn.warnings)


def test_load_episodes_from_paths_warns_on_all_zero_velocities(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """`load_episodes_from_paths` emits warnings on all-zero NPC or self speed files."""
    cfg = BCTrainConfig(burn_in=2, train_len=4, device="cpu", use_bf16=False)
    heur_src = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    base_frames = _make_sourced_episode(
        agent_id=0, session_id=600, episode_id=1, sources=[heur_src] * 4
    )

    zero_npc_frames = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                target=(
                    dataclasses.replace(f.obs.target, vel=(0.0, 0.0, 0.0))
                    if f.obs.target is not None
                    else None
                ),
                nearby=tuple(dataclasses.replace(a, vel=(0.0, 0.0, 0.0)) for a in f.obs.nearby),
            ),
        )
        for f in base_frames
    ]
    npc_path = tmp_path / "all_zero_npc.eqtraj"
    _write_clean_eqtraj(npc_path, header, zero_npc_frames)
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([npc_path], cfg)
    assert [ep.key for ep in eps] == [(0, 600, 1)]
    assert any(
        "NPC observations" in r.message and "all_zero_npc.eqtraj" in r.message
        for r in caplog.records
    )

    zero_self_frames = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                self_state=dataclasses.replace(f.obs.self_state, vel=(0.0, 0.0, 0.0)),
            ),
        )
        for f in base_frames
    ]
    self_path = tmp_path / "all_zero_self.eqtraj"
    _write_clean_eqtraj(self_path, header, zero_self_frames)
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps2 = load_episodes_from_paths([self_path], cfg)
    assert [ep.key for ep in eps2] == [(0, 600, 1)]
    assert any(
        "self observations" in r.message and "all_zero_self.eqtraj" in r.message
        for r in caplog.records
    )


def test_observation_revision_gate_refuses_legacy_and_allows_explicit_opt_in(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Default training loader refuses missing/unmarked/pre-rev-2 recordings with exact reasons."""
    source = REPO_ROOT / "crates" / "eq-client-agent" / "src" / "observe.rs"
    mirrored = re.search(r"const OBSERVATION_REVISION: u32 = (\d+);", source.read_text("utf-8"))
    assert mirrored and int(mirrored[1]) == OBSERVATION_REVISION, "raise the trainer's revision too"
    cfg = BCTrainConfig(burn_in=2, train_len=4, device="cpu", use_bf16=False)
    assert cfg.allow_legacy_recordings is False
    legacy_cfg = dataclasses.replace(cfg, allow_legacy_recordings=True)

    heur_src = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    frames = _make_sourced_episode(agent_id=0, session_id=700, episode_id=1, sources=[heur_src] * 4)

    # 1. Lower revision (observation_revision=1) -> refused by default, allowed with opt-in
    rev1_path = tmp_path / "rev1.eqtraj"
    n1 = write_eqtraj(rev1_path, header, frames)
    write_recording_report(
        rev1_path,
        RecordingReport(
            frames=n1,
            bytes=rev1_path.stat().st_size,
            lost=0,
            error=None,
            observation_revision=1,
        ),
    )
    with pytest.raises(
        ValueError,
        match=rf"observation_revision=1 but this trainer understands only.*{OBSERVATION_REVISION}",
    ):
        load_episodes_from_paths([rev1_path], cfg)
    assert [ep.key for ep in load_episodes_from_paths([rev1_path], legacy_cfg)] == [(0, 700, 1)]

    # 2. Report missing observation_revision field -> refused by default, allowed with opt-in
    unmarked_path = tmp_path / "unmarked.eqtraj"
    n2 = write_eqtraj(unmarked_path, header, frames)
    write_recording_report(
        unmarked_path,
        RecordingReport(
            frames=n2,
            bytes=unmarked_path.stat().st_size,
            lost=0,
            error=None,
            observation_revision=None,
        ),
    )
    assert "observation_revision" not in recording_report_path(unmarked_path).read_text(
        encoding="utf-8"
    )
    with pytest.raises(ValueError, match=r"missing required 'observation_revision'"):
        load_episodes_from_paths([unmarked_path], cfg)
    assert [ep.key for ep in load_episodes_from_paths([unmarked_path], legacy_cfg)] == [(0, 700, 1)]

    # 3. Missing report file altogether -> refused by default, allowed with opt-in
    no_rep_path = tmp_path / "no_report.eqtraj"
    write_eqtraj(no_rep_path, header, frames)
    with pytest.raises(ValueError, match=r"missing report sidecar"):
        load_episodes_from_paths([no_rep_path], cfg)
    # With opt-in, missing report still drops final episode per session and logs warning
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        assert load_episodes_from_paths([no_rep_path], legacy_cfg) == []
    assert any("missing report sidecar" in r.message for r in caplog.records)

    # 4. Invalid observation_revision type (bool/string) -> refused as invalid report sidecar
    bad_rev_path = tmp_path / "bad_rev.eqtraj"
    n4 = write_eqtraj(bad_rev_path, header, frames)
    recording_report_path(bad_rev_path).write_text(
        f'{{"frames": {n4}, "bytes": {bad_rev_path.stat().st_size}, "lost": 0, '
        '"error": null, "observation_revision": true}\n',
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match=r"invalid report sidecar.*observation_revision"):
        load_episodes_from_paths([bad_rev_path], cfg)

    # 5. The trainer's own revision -> accepted with zero warnings; a newer one -> refused
    newer = OBSERVATION_REVISION + 1
    for rev in (OBSERVATION_REVISION, newer):
        path = tmp_path / f"rev{rev}.eqtraj"
        n = write_eqtraj(path, header, frames)
        size = path.stat().st_size
        write_recording_report(
            path, RecordingReport(frames=n, bytes=size, lost=0, observation_revision=rev)
        )
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps_ok = load_episodes_from_paths([tmp_path / f"rev{OBSERVATION_REVISION}.eqtraj"], cfg)
    assert [ep.key for ep in eps_ok] == [(0, 700, 1)]
    assert not [r for r in caplog.records if r.levelno >= logging.WARNING]
    with pytest.raises(ValueError, match=rf"observation_revision={newer} but this trainer"):
        load_episodes_from_paths([tmp_path / f"rev{newer}.eqtraj"], cfg)

    # 6. A report whose writer states no revision stays unmarked
    assert "observation_revision" not in RecordingReport(frames=1, bytes=1, lost=0).to_dict()
    assert "group_lines_spoken" not in RecordingReport(frames=1, bytes=1, lost=0).to_dict()

    # 7. CLI flag defaults to False and is opt-in only
    cli_default = build_arg_parser().parse_args(["--dataset", "a.eqtraj", "--run-dir", "out"])
    assert cli_default.allow_legacy_recordings is False
    cli_opt_in = build_arg_parser().parse_args(
        ["--dataset", "a.eqtraj", "--run-dir", "out", "--allow-legacy-recordings"]
    )
    assert cli_opt_in.allow_legacy_recordings is True


def test_observation_revision_5_report_field_and_mixing_with_rev4(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Revision 5 accepts `group_lines_spoken`, mixes with rev 4 with a warning, and logs revs."""
    import json

    from tests.synthetic_fixtures import make_group_obs

    heur = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )

    def _make_group_frames(agent_id: int, session_id: int, n_ticks: int) -> list[TrajectoryFrame]:
        base = _make_sourced_episode(
            agent_id=agent_id, session_id=session_id, episode_id=1, sources=[heur] * n_ticks
        )
        out: list[TrajectoryFrame] = []
        for t, f in enumerate(base):
            base_g = make_group_obs(tick_ms=1000 + t * 100)
            g_obs = dataclasses.replace(
                base_g,
                self_state=dataclasses.replace(
                    base_g.self_state,
                    pos=(10.0 + t * 0.5, 20.0, 0.0),
                    vel=(5.0, 0.0, 0.0),
                    stuck=False,
                ),
            )
            out.append(dataclasses.replace(f, obs=g_obs))
        return out

    rev4_path = tmp_path / "rev4_group.eqtraj"
    n4 = write_eqtraj(rev4_path, header, _make_group_frames(agent_id=1, session_id=901, n_ticks=6))
    write_recording_report(
        rev4_path,
        RecordingReport(
            frames=n4,
            bytes=rev4_path.stat().st_size,
            lost=0,
            observation_revision=4,
        ),
    )

    rev5_path = tmp_path / "rev5_group.eqtraj"
    n5 = write_eqtraj(rev5_path, header, _make_group_frames(agent_id=2, session_id=902, n_ticks=8))
    write_recording_report(
        rev5_path,
        RecordingReport(
            frames=n5,
            bytes=rev5_path.stat().st_size,
            lost=0,
            observation_revision=5,
            group_lines_spoken=True,
        ),
    )

    # 1. group_lines_spoken round-trips in report JSON & inspect_recording, and rejects non-bool
    rep5 = read_recording_report(rev5_path)
    assert rep5 is not None
    assert rep5.observation_revision == 5
    assert rep5.group_lines_spoken is True
    insp5 = inspect_recording(rev5_path)
    assert insp5["observation_revision"] == 5
    assert insp5["group_lines_spoken"] is True
    assert inspect_recording(rev4_path)["group_lines_spoken"] is None

    bad_spoken_path = tmp_path / "bad_spoken.eqtraj"
    nb = write_eqtraj(
        bad_spoken_path, header, _make_group_frames(agent_id=3, session_id=903, n_ticks=6)
    )
    recording_report_path(bad_spoken_path).write_text(
        f'{{"frames": {nb}, "bytes": {bad_spoken_path.stat().st_size}, "lost": 0, '
        '"error": null, "observation_revision": 5, "group_lines_spoken": 1}\n',
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match=r"invalid report sidecar.*group_lines_spoken"):
        load_episodes_from_paths([bad_spoken_path], BCTrainConfig(device="cpu", use_bf16=False))

    cfg = BCTrainConfig(
        burn_in=1,
        train_len=3,
        window_stride=2,
        batch_size=2,
        epochs=1,
        val_fraction=0.5,
        device="cpu",
        use_bf16=False,
        enable_tensorboard=False,
    )

    # 2. Revision 4 alone and revision 5 alone both load cleanly with zero warnings
    for single_path, expected_rev in ((rev4_path, 4), (rev5_path, 5)):
        with caplog.at_level(logging.WARNING):
            caplog.clear()
            eps = load_episodes_from_paths([single_path], cfg)
        assert len(eps) == 1
        assert eps[0].observation_revision == expected_rev
        assert not [r for r in caplog.records if r.levelno >= logging.WARNING]

    # 3. Mixing rev 4 + rev 5 is allowed with a clear warning, and recorded in training reports
    run_dir = tmp_path / "run_mixed_4_5"
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        res = train_bc([rev4_path, rev5_path], run_dir, cfg)
    assert any(
        "Mixed observation revisions 4 and 5" in r.message and "group mana chat" in r.message
        for r in caplog.records
    )
    assert res.observation_revisions == (4, 5)
    assert res.observation_revision_counts == {
        "4": {"episodes": 1, "frames": 6},
        "5": {"episodes": 1, "frames": 8},
    }
    cfg_json = json.loads((run_dir / "config.json").read_text(encoding="utf-8"))
    metrics_json = json.loads((run_dir / "metrics.json").read_text(encoding="utf-8"))
    assert cfg_json["observation_revisions"] == [4, 5]
    assert cfg_json["observation_revision_counts"] == res.observation_revision_counts
    assert metrics_json["observation_revisions"] == [4, 5]
    assert metrics_json["observation_revision_counts"] == res.observation_revision_counts


def test_aggregate_stats_weights_loss_by_supervised_steps() -> None:
    """Epoch loss is weighted by `supervised_steps` so small/zero tail batches don't skew it."""

    def _chunk(loss: float, steps: int) -> dict[str, object]:
        zeros_head = dict.fromkeys(HEAD_NAMES, 0)
        zeros_rare = {"taunt": 0, "assist": 0, "sit": 0, "target_switch": 0}
        return {
            "loss": loss,
            "supervised_steps": steps,
            "steer_mse_sum": 0.0,
            "steer_cnt": 0,
            "correct": dict(zeros_head),
            "total": dict(zeros_head),
            "masked_human": dict(zeros_head),
            "masked_total": dict(zeros_head),
            "rare_hits": dict(zeros_rare),
            "rare_total": dict(zeros_rare),
        }

    # 100-step batch (loss=1.0), 10-step tail batch (loss=5.0), and 0-step warmup batch (loss=99.0)
    agg = _aggregate_stats([_chunk(1.0, 100), _chunk(5.0, 10), _chunk(99.0, 0)])
    assert agg.supervised_steps == 110
    assert agg.loss == pytest.approx((1.0 * 100 + 5.0 * 10) / 110)

    # All-zero supervised steps -> loss cleanly 0.0 without ZeroDivisionError
    zero_agg = _aggregate_stats([_chunk(4.2, 0), _chunk(1.5, 0)])
    assert zero_agg.supervised_steps == 0
    assert zero_agg.loss == 0.0


def test_recording_exclusions_schema_roundtrip_and_validation(tmp_path: Path) -> None:
    """`<recording>.exclude.json` round-trips cleanly and rejects malformed schemas loudly."""
    eq_path = tmp_path / "run.eqtraj"
    assert recording_exclude_path(eq_path).name == "run.eqtraj.exclude.json"
    assert read_recording_exclusions(eq_path) is None

    excls = RecordingExclusions(
        exclusions=(
            RecordingExclusion(
                slot=3,
                from_frame=4711,
                to_frame=None,
                from_tick=788,
                to_tick=None,
                reason="stuck at an obstacle",
            ),
            RecordingExclusion(slot=5, episode_id=2, reason="exclude episode 2 of slot 5"),
        )
    )
    write_recording_exclusions(eq_path, excls)
    loaded = read_recording_exclusions(eq_path)
    assert loaded == excls

    # Invalid top-level & entry payloads must raise ValueError
    bad_payloads: list[object] = [
        [],
        {"version": 2, "exclusions": []},
        {"version": True, "exclusions": []},
        {"version": 1, "exclusions": [], "extra": 1},
        {"version": 1, "exclusions": "not-a-list"},
        {"version": 1, "exclusions": [{"slot": 1, "reason": "ok", "start_tick": 5}]},
        {"version": 1, "exclusions": [{"slot": -1, "reason": "neg slot"}]},
        {"version": 1, "exclusions": [{"slot": True, "reason": "bool slot"}]},
        {"version": 1, "exclusions": [{"slot": 1, "reason": "   "}]},
        {"version": 1, "exclusions": [{"slot": 1, "from_frame": 10, "to_frame": 5, "reason": "x"}]},
        {"version": 1, "exclusions": [{"slot": 1, "from_tick": 10, "to_tick": 5, "reason": "x"}]},
        {"version": 1, "exclusions": [{"slot": 1, "from_tick": True, "reason": "x"}]},
    ]
    for payload in bad_payloads:
        with pytest.raises(ValueError):
            RecordingExclusions.from_dict(payload)


def test_apply_recording_exclusions_tail_middle_whole_slot_and_crosscheck() -> None:
    """Exclusions cut episodes as truncated (never finished), never join gaps, and cross-check."""
    heur = TrajectorySource(kind="Heuristic")
    slot1 = _make_sourced_episode(agent_id=1, session_id=10, episode_id=2, sources=[heur] * 10)
    slot3 = _make_sourced_episode(agent_id=3, session_id=30, episode_id=2, sources=[heur] * 10)

    # Mark last frame of slot1 as SelfDied (natural finish) and tick 4 of slot3 as SelfDied
    # (right before a tail cut — cut must still force truncated=True, terminated=False!).
    slot1[-1] = dataclasses.replace(
        slot1[-1],
        obs=dataclasses.replace(slot1[-1].obs, events=(AgentEvent(kind="SelfDied"),)),
    )
    slot3[4] = dataclasses.replace(
        slot3[4],
        obs=dataclasses.replace(slot3[4].obs, events=(AgentEvent(kind="SelfDied"),)),
    )

    # Interleave slots so file_idx != tick_id: slot1 at even indices, slot3 at odd indices.
    interleaved: list[TrajectoryFrame] = []
    for f1, f3 in zip(slot1, slot3, strict=True):
        interleaved.append(f1)
        interleaved.append(f3)

    # 1. Middle cut on slot 1 (ticks 3..5 == file 6..10) + tail cut on slot 3 (tick >= 5)
    excls = RecordingExclusions(
        exclusions=(
            RecordingExclusion(
                slot=1,
                from_frame=6,
                to_frame=10,
                from_tick=3,
                to_tick=5,
                reason="middle glitch",
            ),
            RecordingExclusion(
                slot=3,
                from_frame=11,
                to_frame=None,
                from_tick=5,
                to_tick=None,
                reason="stuck at obstacle",
            ),
        )
    )
    applied = apply_recording_exclusions(interleaved, excls, source="interleaved.eqtraj")
    assert applied.excluded_frame_count == 3 + 5
    assert applied.kept_frame_count == 7 + 5
    assert len(applied.segments) == 3

    s1_a, s1_b, s3_a = applied.segments
    # Slot 1 segment 0: ticks 0..2, ended by middle cut -> truncated=True, terminated=False
    assert s1_a.key == (1, 10, 2)
    assert s1_a.segment_index == 0
    assert [f.tick_id for f in s1_a.frames] == [0, 1, 2]
    assert s1_a.truncated is True
    assert s1_a.terminated is False
    assert s1_a.cut_by_exclusion is True
    assert s1_a.started_after_cut is False

    # Slot 1 segment 1: ticks 6..9, separate segment after gap (never joined!), natural SelfDied end
    assert s1_b.key == (1, 10, 2)
    assert s1_b.segment_index == 1
    assert [f.tick_id for f in s1_b.frames] == [6, 7, 8, 9]
    assert s1_b.started_after_cut is True
    assert s1_b.cut_by_exclusion is False
    assert s1_b.terminated is True
    assert s1_b.truncated is False

    # Slot 3 segment 0: ticks 0..4, cut off at tick 5 -> truncated=True, terminated=False
    # even though tick 4 carried SelfDied!
    assert s3_a.key == (3, 30, 2)
    assert [f.tick_id for f in s3_a.frames] == [0, 1, 2, 3, 4]
    assert s3_a.truncated is True
    assert s3_a.terminated is False
    assert s3_a.cut_by_exclusion is True

    # 2. Whole-slot exclusion (all 4 bounds None) removes slot 3 completely
    whole = apply_recording_exclusions(
        interleaved,
        RecordingExclusions(exclusions=(RecordingExclusion(slot=3, reason="bad slot"),)),
    )
    assert [seg.key for seg in whole.segments] == [(1, 10, 2)]
    assert whole.excluded_frame_count == 10

    # 3. Mismatched frame vs tick bounds raises ValueError (catches file-idx vs tick mixup)
    bad_mismatch = RecordingExclusions(
        exclusions=(
            RecordingExclusion(
                slot=3,
                from_frame=11,
                from_tick=11,  # wrong: file index 11 is tick 5!
                reason="bad mixup",
            ),
        )
    )
    with pytest.raises(ValueError, match="mismatched frame bounds"):
        apply_recording_exclusions(interleaved, bad_mismatch)

    # 4. Nonexistent slot raises ValueError explicitly
    bad_slot = RecordingExclusions(
        exclusions=(RecordingExclusion(slot=99, from_tick=0, reason="nonexistent slot"),)
    )
    with pytest.raises(ValueError, match="not present"):
        apply_recording_exclusions(interleaved, bad_slot)

    # 5. Out-of-range bounds on an existing slot matching 0 frames raises ValueError
    bad_zero = RecordingExclusions(
        exclusions=(RecordingExclusion(slot=1, from_tick=999, reason="beyond end"),)
    )
    with pytest.raises(ValueError, match="matched 0 frames"):
        apply_recording_exclusions(interleaved, bad_zero)

    # 6. Overlapping exclusion ranges on the same slot raise ValueError
    bad_overlap = RecordingExclusions(
        exclusions=(
            RecordingExclusion(slot=1, from_tick=2, to_tick=5, reason="first range"),
            RecordingExclusion(slot=1, from_tick=5, to_tick=7, reason="overlaps tick 5"),
        )
    )
    with pytest.raises(ValueError, match="overlaps earlier exclusion"):
        apply_recording_exclusions(interleaved, bad_overlap)


def test_load_episodes_and_train_bc_respect_exclusions_without_joining_gaps(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """`load_episodes_from_paths` and `train_bc` keep cut segments disjoint and in one split."""
    cfg = BCTrainConfig(
        burn_in=1,
        train_len=2,
        window_stride=2,
        batch_size=2,
        epochs=1,
        val_fraction=0.5,
        device="cpu",
        use_bf16=False,
        enable_tensorboard=False,
    )
    heur = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    # Two slots: slot 1 has a middle cut (ticks 4..6 excluded -> segments [0..3] and [7..11]),
    # slot 2 is clean (ticks 0..7). Interleave so file_idx != tick_id.
    slot1 = _make_sourced_episode(agent_id=1, session_id=11, episode_id=1, sources=[heur] * 12)
    slot2 = _make_sourced_episode(agent_id=2, session_id=22, episode_id=1, sources=[heur] * 8)
    frames: list[TrajectoryFrame] = []
    for i in range(12):
        frames.append(slot1[i])
        if i < 8:
            frames.append(slot2[i])

    rec_path = tmp_path / "cut_run.eqtraj"
    _write_clean_eqtraj(rec_path, header, frames)
    write_recording_exclusions(
        rec_path,
        RecordingExclusions(
            exclusions=(
                RecordingExclusion(
                    slot=1,
                    from_frame=8,
                    to_frame=12,
                    from_tick=4,
                    to_tick=6,
                    reason="stuck mid-run",
                ),
            )
        ),
    )

    with caplog.at_level(logging.INFO):
        caplog.clear()
        eps = load_episodes_from_paths([rec_path], cfg)
    assert any(
        "Excluded 3 frame(s)" in r.message
        and "slot 1" in r.message
        and "stuck mid-run" in r.message
        for r in caplog.records
    )
    assert [(ep.key, ep.segment_index, ep.length) for ep in eps] == [
        ((1, 11, 1), 0, 4),
        ((1, 11, 1), 1, 5),
        ((2, 22, 1), 0, 8),
    ]
    assert eps[0].truncated is True
    assert eps[0].terminated is False
    assert eps[0].cut_by_exclusion is True
    assert eps[1].recurrent_reset[0]  # fresh recurrent reset after gap
    assert eps[1].truncated is True and eps[1].terminated is False

    # End-to-end train_bc must keep BOTH segments of slot 1 (neither overwritten!) in one split
    res = train_bc([rec_path], tmp_path / "bc_out", cfg)
    assert res.train_episodes + res.val_episodes == 3
    assert {res.train_episodes, res.val_episodes} == {1, 2}

    # Malformed .exclude.json must fail loudly rather than silently training on excluded frames
    recording_exclude_path(rec_path).write_text(
        '{"version": 99, "exclusions": []}\n', encoding="utf-8"
    )
    with pytest.raises(ValueError, match="Unsupported RecordingExclusions version"):
        load_episodes_from_paths([rec_path], cfg)


def test_check_recording_stuck_safety_and_loader_warnings(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Stuck safety check reports per-slot stuck & still-with-target time and catches stalls."""
    # 1. Empty frames -> clean report
    empty = check_recording_stuck_safety([], source="empty.eqtraj")
    assert empty.frames_checked == 0
    assert empty.slots == ()
    assert empty.warnings == ()

    heur = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )

    # Slot 1: healthy melee fighting (standing still IN melee range for 16 ticks = 1.6 s) +
    # 4 moving ticks with zeroed velocity but changing pos (must NOT count as still!)
    s1_raw = _make_sourced_episode(agent_id=1, session_id=101, episode_id=1, sources=[heur] * 20)
    s1: list[TrajectoryFrame] = []
    for t, f in enumerate(s1_raw):
        pos = (float(t - 15) if t >= 16 else 0.0, 0.0, 0.0)
        assert f.obs.target is not None
        s1.append(
            dataclasses.replace(
                f,
                obs=dataclasses.replace(
                    f.obs,
                    self_state=dataclasses.replace(
                        f.obs.self_state, pos=pos, vel=(0.0, 0.0, 0.0), stuck=False
                    ),
                    target=dataclasses.replace(f.obs.target, in_melee_range=True),
                ),
            )
        )

    # Slot 2: stuck=True from tick 10..69 (60 ticks = 6.0 s >= 5.0 s warn threshold)
    s2_raw = _make_sourced_episode(agent_id=2, session_id=102, episode_id=1, sources=[heur] * 70)
    s2: list[TrajectoryFrame] = []
    for t, f in enumerate(s2_raw):
        assert f.obs.target is not None
        s2.append(
            dataclasses.replace(
                f,
                obs=dataclasses.replace(
                    f.obs,
                    self_state=dataclasses.replace(
                        f.obs.self_state,
                        pos=(float(t) if t < 10 else 9.0, 0.0, 0.0),
                        vel=(10.0, 0.0, 0.0) if t < 10 else (0.0, 0.0, 0.0),
                        stuck=(t >= 10),
                    ),
                    target=dataclasses.replace(f.obs.target, in_melee_range=(t < 10)),
                ),
            )
        )

    # Slot 3: stuck=False, standing still out of melee range with a target for 110 ticks (11.0 s)
    s3_raw = _make_sourced_episode(agent_id=3, session_id=103, episode_id=1, sources=[heur] * 115)
    s3: list[TrajectoryFrame] = []
    for t, f in enumerate(s3_raw):
        assert f.obs.target is not None
        s3.append(
            dataclasses.replace(
                f,
                obs=dataclasses.replace(
                    f.obs,
                    self_state=dataclasses.replace(
                        f.obs.self_state,
                        pos=(float(t) if t < 5 else 4.0, 0.0, 0.0),
                        vel=(10.0, 0.0, 0.0) if t < 5 else (0.0, 0.0, 0.0),
                        stuck=False,
                    ),
                    target=dataclasses.replace(f.obs.target, in_melee_range=(t < 5)),
                ),
            )
        )

    all_frames = [*s1, *s2, *s3]
    report = check_recording_stuck_safety(all_frames, source="stalls.eqtraj")
    assert [s.slot for s in report.slots] == [1, 2, 3]
    st1, st2, st3 = report.slots

    # Slot 1: 0 stuck, 1.6 s still in melee (moving ticks 16..19 excluded via pos delta)
    assert st1.stuck_ticks == 0
    assert st1.still_with_target_ticks == 16
    assert st1.still_with_target_out_of_melee_ticks == 0

    # Slot 2: 60 stuck ticks starting at file index 20+10=30, tick 10
    assert st2.stuck_ticks == 60
    assert st2.stuck_sec == pytest.approx(6.0)
    assert st2.first_stuck_frame == 30
    assert st2.first_stuck_tick == 10
    assert st2.last_stuck_tick == 69

    # Slot 3: 0 stuck ticks, 110 out-of-melee still ticks starting at file index 90+5=95, tick 5
    assert st3.stuck_ticks == 0
    assert st3.still_with_target_out_of_melee_ticks == 110
    assert st3.max_still_out_of_melee_run_sec == pytest.approx(11.0)
    assert st3.max_still_out_of_melee_start_frame == 95
    assert st3.max_still_out_of_melee_start_tick == 5

    # Warnings fire for slots 2 and 3, NOT slot 1
    assert not any("Slot 1" in w for w in report.warnings)
    assert any(
        "Slot 2" in w and "first_frame=30" in w and "first_tick=10" in w for w in report.warnings
    )
    assert any(
        "Slot 3" in w and "start_frame=95" in w and "start_tick=5" in w for w in report.warnings
    )

    # End-to-end: load_episodes_from_paths warns before exclusions, clean after .exclude.json
    rec_path = tmp_path / "stalls.eqtraj"
    _write_clean_eqtraj(rec_path, header, all_frames)
    cfg = BCTrainConfig(burn_in=1, train_len=2, device="cpu", use_bf16=False)

    with caplog.at_level(logging.WARNING):
        caplog.clear()
        load_episodes_from_paths([rec_path], cfg)
    assert any("Slot 2" in r.message for r in caplog.records)
    assert any("Slot 3" in r.message for r in caplog.records)

    write_recording_exclusions(
        rec_path,
        RecordingExclusions(
            exclusions=(
                RecordingExclusion(slot=2, from_frame=30, from_tick=10, reason="stuck"),
                RecordingExclusion(slot=3, from_frame=95, from_tick=5, reason="stalled oor"),
            )
        ),
    )
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        eps = load_episodes_from_paths([rec_path], cfg)
    assert not [r for r in caplog.records if r.levelno >= logging.WARNING]
    assert [(ep.key[0], ep.length, ep.truncated, ep.terminated) for ep in eps] == [
        (1, 20, True, False),
        (2, 10, True, False),
        (3, 5, True, False),
    ]

    # inspect_recording reports both before and after exclusions accurately
    inspected = inspect_recording(rec_path)
    assert inspected["frames_excluded"] == 60 + 110
    assert inspected["frames_kept"] == 20 + 10 + 5
    assert len(inspected["stuck_before_exclusions"]["warnings"]) == 2
    assert inspected["stuck_after_exclusions"]["warnings"] == []


def test_check_recording_self_velocity_consistency_catches_mismatch_and_skips_jumps(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Self-velocity check flags `vel` vs `pos` delta mismatches and ignores zone/respawn jumps."""
    heur = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )

    # Slot 1: consistent 20 u/s run (2.0 u per 100 ms), with a ZoneChanged jump at tick 5
    # and a SelfRespawned jump at tick 10 -> 0 mismatches, 2 jumps skipped.
    s1_raw = _make_sourced_episode(agent_id=1, session_id=201, episode_id=1, sources=[heur] * 14)
    s1: list[TrajectoryFrame] = []
    x = 0.0
    for t, f in enumerate(s1_raw):
        events = ()
        if t == 5:
            x += 500.0
            events = (AgentEvent(kind="ZoneChanged", zone="ecommons", admission_id=8),)
        elif t == 10:
            x -= 300.0
            events = (AgentEvent(kind="SelfRespawned", zone="ecommons"),)
        elif t > 0:
            x += 2.0
        s1.append(
            dataclasses.replace(
                f,
                obs=dataclasses.replace(
                    f.obs,
                    zone="ecommons" if t >= 5 else "qeynos2",
                    admission_id=8 if t >= 5 else 7,
                    self_state=dataclasses.replace(
                        f.obs.self_state,
                        pos=(x, 0.0, 0.0),
                        vel=(20.0, 0.0, 0.0) if t not in (5, 10) else (0.0, 0.0, 0.0),
                    ),
                    events=events,
                ),
            )
        )

    # Slot 2: moving 2.5 u per 100 ms (25 u/s) while self_state.vel stays (0, 0, 0) for 7 ticks
    # (ticks 3..9) -> must warn naming slot 2, first_frame, and first_tick=3!
    s2_raw = _make_sourced_episode(agent_id=2, session_id=202, episode_id=1, sources=[heur] * 12)
    s2: list[TrajectoryFrame] = []
    for t, f in enumerate(s2_raw):
        moving = t >= 3
        s2.append(
            dataclasses.replace(
                f,
                obs=dataclasses.replace(
                    f.obs,
                    self_state=dataclasses.replace(
                        f.obs.self_state,
                        pos=(2.5 * max(0, t - 2), 0.0, 0.0),
                        vel=(0.0, 0.0, 0.0),
                    ),
                    events=(),
                ),
            )
            if moving
            else dataclasses.replace(
                f,
                obs=dataclasses.replace(
                    f.obs,
                    self_state=dataclasses.replace(
                        f.obs.self_state, pos=(0.0, 0.0, 0.0), vel=(0.0, 0.0, 0.0)
                    ),
                    events=(),
                ),
            )
        )

    all_frames = [*s1, *s2]
    report = check_recording_self_velocity_consistency(all_frames, source="vel_check.eqtraj")
    assert [s.slot for s in report.slots] == [1, 2]
    st1, st2 = report.slots

    assert st1.jumps_skipped == 2
    assert st1.mismatch_ticks == 0
    assert not any("Slot 1" in w for w in report.warnings)

    assert st2.mismatch_ticks == 9
    assert st2.first_mismatch_frame == 14 + 3
    assert st2.first_mismatch_tick == 3
    assert st2.first_reported_speed == pytest.approx(0.0)
    assert st2.first_implied_speed == pytest.approx(25.0)
    assert any(
        "Slot 2" in w and "first_frame=17" in w and "first_tick=3" in w for w in report.warnings
    )

    # Wired into load_episodes_from_paths -> emits WARNING naming slot 2 & first_tick=3
    rec_path = tmp_path / "vel_check.eqtraj"
    _write_clean_eqtraj(rec_path, header, all_frames)
    cfg = BCTrainConfig(burn_in=1, train_len=2, device="cpu", use_bf16=False)
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        load_episodes_from_paths([rec_path], cfg)
    assert any(
        "Slot 2" in r.message
        and "self_state.vel disagrees" in r.message
        and "first_tick=3" in r.message
        for r in caplog.records
    )


def test_multi_episode_tick_only_exclusion_rejected_without_episode_id() -> None:
    """Tick-only exclusion without `episode_id` is refused when a slot has > 1 episode."""
    heur = TrajectorySource(kind="Heuristic")
    ep1 = _make_sourced_episode(agent_id=1, session_id=10, episode_id=1, sources=[heur] * 5)
    ep2 = _make_sourced_episode(agent_id=1, session_id=10, episode_id=2, sources=[heur] * 5)
    frames = [*ep1, *ep2]

    # Ambiguous tick-only exclusion across 2 episodes -> refused
    ambiguous = RecordingExclusions(
        exclusions=(RecordingExclusion(slot=1, from_tick=2, to_tick=3, reason="ambiguous"),)
    )
    with pytest.raises(ValueError, match="without 'episode_id' or frame bounds"):
        apply_recording_exclusions(frames, ambiguous, source="multi_ep.eqtraj")

    # Naming episode_id disambiguates and cuts only episode 2, leaving episode 1 intact
    scoped = RecordingExclusions(
        exclusions=(
            RecordingExclusion(slot=1, episode_id=2, from_tick=2, to_tick=3, reason="ep2 only"),
        )
    )
    res = apply_recording_exclusions(frames, scoped)
    assert [(s.key[2], [f.tick_id for f in s.frames]) for s in res.segments] == [
        (1, [0, 1, 2, 3, 4]),
        (2, [0, 1]),
        (2, [4]),
    ]

    # Using frame bounds without episode_id also disambiguates cleanly (indices 7..8 = ep2 t2..3)
    by_frame = RecordingExclusions(
        exclusions=(RecordingExclusion(slot=1, from_frame=7, to_frame=8, reason="ep2 frames"),)
    )
    res_f = apply_recording_exclusions(frames, by_frame)
    assert [(s.key[2], [f.tick_id for f in s.frames]) for s in res_f.segments] == [
        (1, [0, 1, 2, 3, 4]),
        (2, [0, 1]),
        (2, [4]),
    ]


def test_disable_steer_masks_training_and_checkpoint_serving(tmp_path: Path) -> None:
    """`allow_steer=False` (`--disable-steer`) masks out `Steer` in training and serving."""
    from eq_agent_trainer.contract import AgentStepInput, TickBatch

    cli_default = build_arg_parser().parse_args(["--dataset", "a.eqtraj", "--run-dir", "out"])
    assert cli_default.disable_steer is False
    cli_disabled = build_arg_parser().parse_args(
        ["--dataset", "a.eqtraj", "--run-dir", "out", "--disable-steer"]
    )
    assert cli_disabled.disable_steer is True

    # Featurizer mask check
    obs = make_solo_obs(tick_ms=1000)
    feat_no_steer = featurize_observation(obs, config=FeaturizerConfig(allow_steer=False))
    assert bool(feat_no_steer.masks.locomotion_mode[1]) is False
    assert feat_no_steer.masks.steer_active is False

    # Train tiny heuristic-only checkpoint with allow_steer=False (StickTarget / Idle only)
    heur = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    frames: list[TrajectoryFrame] = []
    for ep_id in (1, 2):
        raw = _make_sourced_episode(agent_id=1, session_id=10, episode_id=ep_id, sources=[heur] * 6)
        for t, f in enumerate(raw):
            loco = (
                LocomotionIntent(kind="StickTarget", spawn_id=201, revision=3, desired_range=8.0)
                if t % 2 == 0
                else LocomotionIntent(kind="Idle")
            )
            frames.append(
                dataclasses.replace(
                    f,
                    intent=dataclasses.replace(f.intent, locomotion=loco),
                    applied_steer=(0.0, 0.0, 0.0),
                )
            )
    rec_path = tmp_path / "no_steer.eqtraj"
    _write_clean_eqtraj(rec_path, header, frames)

    cfg = BCTrainConfig(
        burn_in=1,
        train_len=3,
        window_stride=2,
        batch_size=2,
        epochs=1,
        val_fraction=0.5,
        device="cpu",
        use_bf16=False,
        enable_tensorboard=False,
        allow_steer=False,
    )
    res = train_bc([rec_path], tmp_path / "run_no_steer", cfg)
    assert res.final_train_metrics.steer_mse == 0.0
    assert res.final_train_metrics.action_metrics["loco:Steer"].predicted == 0
    assert "ability:Kick" in res.best_val_metrics.action_metrics_tol5

    # Checkpoint metadata & featurizer_config.json persist allow_steer=False
    loaded_fcfg = FeaturizerConfig.load_json(res.run_dir / "featurizer_config.json")
    assert loaded_fcfg.allow_steer is False
    _, _, ckpt_fcfg = unpack_policy_checkpoint_metadata(
        torch.load(res.best_checkpoint, map_location="cpu", weights_only=True)
    )
    assert ckpt_fcfg is not None and ckpt_fcfg.allow_steer is False

    # Loaded inference engine must NEVER pick Steer even with +1000 logit bias on Steer (index 1)
    # and even when target_changed triggers mask recomputation!
    engine = load_engine_from_checkpoint(res.best_checkpoint, device="cpu", deterministic=True)
    with torch.no_grad():
        engine.model.locomotion_mode_head.bias.zero_()
        engine.model.locomotion_mode_head.bias[1] = 1000.0
        engine.model.target_fixed_head.bias.zero_()
        engine.model.target_fixed_head.bias[1] = 1000.0  # force ClearTarget -> target_changed=True

    batch = TickBatch(
        protocol_version=1,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=1,
        steps=(
            AgentStepInput(
                agent_id=1,
                session_id=10,
                control_epoch=1,
                episode_id=1,
                tick_id=1,
                episode_reset=True,
                recurrent_reset=True,
                prev_tick_fallback=False,
                obs=obs,
            ),
        ),
    )
    reply = engine.step_batch(1, batch)
    assert reply.actions[0].intent.locomotion.kind != "Steer"

    # Conflicting allow_steer=False with explicit FeaturizerConfig(allow_steer=True) raises
    with pytest.raises(ValueError, match="allow_steer=False conflicts"):
        train_bc(
            [rec_path],
            tmp_path / "run_conflict",
            cfg,
            featurizer_config=FeaturizerConfig(allow_steer=True),
        )


def test_per_action_precision_recall_fp_rate_and_metrics_json(tmp_path: Path) -> None:
    """Per-action metrics track exact support, predicted, TP, FP, recall, precision, and RSS."""
    import json

    from eq_agent_trainer.constants import ABILITY_SLOTS

    # Verify exact TP/FP/recall/precision math in _aggregate_stats
    kick_idx = 1 + ABILITY_SLOTS.index("Kick")
    model = TacticalPolicyNet()
    with torch.no_grad():
        # Force deterministic predictions: Kick always, Sit always, AttackOn never
        for head in (
            model.locomotion_mode_head,
            model.target_fixed_head,
            model.auto_attack_head,
            model.ability_head,
            model.posture_head,
        ):
            head.weight.zero_()
            head.bias.zero_()
        model.ability_head.bias[kick_idx] = 20.0
        model.posture_head.bias[2] = 20.0  # Sit
        model.auto_attack_head.bias[0] = 20.0  # NoOp (misses AttackOn)

    heur = TrajectorySource(kind="Heuristic")
    raw = _make_sourced_episode(agent_id=1, session_id=50, episode_id=1, sources=[heur] * 4)
    # Build 4 ticks where Kick & Sit are always unmasked, with labels:
    # tick 0: Kick=True, Sit=False, AttackOn=True
    # tick 1: Kick=False, Sit=False, AttackOn=False
    # tick 2: Kick=True, Sit=True, AttackOn=False
    # tick 3: Kick=False, Sit=False, AttackOn=False
    frames: list[TrajectoryFrame] = []
    for t, f in enumerate(raw):
        assert f.obs.target is not None
        obs = dataclasses.replace(
            f.obs,
            self_state=dataclasses.replace(
                f.obs.self_state, auto_attack_on=False, posture="Standing"
            ),
            target=dataclasses.replace(f.obs.target, is_hitting_me=False),
            nearby=tuple(dataclasses.replace(a, is_hitting_me=False) for a in f.obs.nearby),
        )
        combat = CombatIntent(
            auto_attack=True if t == 0 else None,
            ability="Kick" if t in (0, 2) else None,
            posture="Sit" if t == 2 else None,
        )
        frames.append(
            dataclasses.replace(
                f,
                obs=obs,
                intent=dataclasses.replace(f.intent, combat=combat),
            )
        )

    cfg = BCTrainConfig(burn_in=0, train_len=4, batch_size=1, device="cpu", use_bf16=False)
    ep = prepare_episode((1, 50, 1), frames, cfg)
    batch = collate_windows([ep], [(0, 0)], burn_in=0, train_len=4, device="cpu")
    _, st = compute_bc_chunk_loss(model, batch, cfg)
    agg = _aggregate_stats([st])

    # Kick: support=2 (t=0,2), predicted=4 (all 4 ticks), tp=2, fp=2 -> recall=1.0, precision=0.5
    m_kick = agg.action_metrics["ability:Kick"]
    assert isinstance(m_kick, ActionClassMetrics)
    assert m_kick.support == 2
    assert m_kick.predicted == 4
    assert m_kick.true_positives == 2
    assert m_kick.false_positives == 2
    assert m_kick.recall == pytest.approx(1.0)
    assert m_kick.precision == pytest.approx(0.5)
    assert m_kick.fp_rate == pytest.approx(1.0)  # 2 FP out of 2 negative ticks

    # Sit: support=1 (t=2), predicted=4, tp=1, fp=3 -> recall=1.0, precision=0.25, fp_rate=1.0
    m_sit = agg.action_metrics["posture:Sit"]
    assert m_sit.support == 1
    assert m_sit.true_positives == 1
    assert m_sit.false_positives == 3
    assert m_sit.precision == pytest.approx(0.25)

    # AttackOn: support=1 (t=0), predicted=0 -> recall=0.0, precision=None
    m_atk = agg.action_metrics["auto_attack:AttackOn"]
    assert m_atk.support == 1
    assert m_atk.predicted == 0
    assert m_atk.recall == pytest.approx(0.0)
    assert m_atk.precision is None

    # summarize_dataset_action_counts & train_bc metrics.json
    counts = summarize_dataset_action_counts([ep])
    assert counts["ability"]["Kick"] == 2
    assert counts["posture"]["Sit"] == 1
    assert counts["auto_attack"]["AttackOn"] == 1

    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    rec_path = tmp_path / "metrics_run.eqtraj"
    _write_clean_eqtraj(rec_path, header, frames)
    res = train_bc(
        [rec_path],
        tmp_path / "metrics_out",
        BCTrainConfig(
            burn_in=0,
            train_len=4,
            batch_size=1,
            epochs=1,
            val_fraction=0.0,
            device="cpu",
            use_bf16=False,
            enable_tensorboard=False,
        ),
    )
    assert res.peak_rss_mb is not None and res.peak_rss_mb > 0.0
    assert res.dataset_action_counts["ability"]["Kick"] == 2
    saved = json.loads((res.run_dir / "metrics.json").read_text(encoding="utf-8"))
    assert saved["peak_rss_mb"] == res.peak_rss_mb
    assert saved["dataset_action_counts"]["ability"]["Kick"] == 2
    assert "ability:Kick" in saved["best_val_metrics"]["action_metrics"]
    assert "posture:Sit" in saved["best_val_metrics"]["action_metrics"]
    assert "ability:Kick" in saved["best_val_metrics"]["action_metrics_tol5"]
    assert "posture:Sit" in saved["best_val_metrics"]["action_metrics_tol5"]
    assert not any(k.startswith("loco:") for k in saved["best_val_metrics"]["action_metrics_tol5"])


def test_tolerant_action_metrics_1to1_creature_identity_and_boundaries() -> None:
    """±5-tick metrics enforce 1-to-1 matching, creature identity, and episode/gap boundaries."""
    import numpy as np

    from eq_agent_trainer.constants import ABILITY_SLOTS
    from eq_agent_trainer.featurizer import TARGET_PTR_ENTITY_OFFSET
    from tests.synthetic_fixtures import make_actor

    # 1. Exact 1-to-1 matcher boundary & spam tests
    assert match_events_within_tolerance([10], [11], tolerance_ticks=5) == 1
    assert match_events_within_tolerance([10], [5], tolerance_ticks=5) == 1
    assert match_events_within_tolerance([10], [15], tolerance_ticks=5) == 1
    assert match_events_within_tolerance([10], [16], tolerance_ticks=5) == 0
    # 10 consecutive predictions around a single GT tick -> ONLY 1 hit (9 false positives)
    assert match_events_within_tolerance([10], list(range(6, 16)), tolerance_ticks=5) == 1

    # 2. Target change matches by creature (spawn_id, revision), NOT entity list slot index!
    heur = TrajectorySource(kind="Heuristic")
    raw = _make_sourced_episode(agent_id=1, session_id=77, episode_id=1, sources=[heur] * 16)
    mob_a_near = make_actor(spawn_id=501, revision=2, distance=8.0, pos=(10.0, 28.0, 0.0))
    mob_b_far = make_actor(spawn_id=502, revision=2, distance=18.0, pos=(10.0, 38.0, 0.0))
    mob_b_near = make_actor(spawn_id=502, revision=2, distance=7.0, pos=(10.0, 27.0, 0.0))
    mob_a_far = make_actor(spawn_id=501, revision=2, distance=19.0, pos=(10.0, 39.0, 0.0))

    frames: list[TrajectoryFrame] = []
    for t, f in enumerate(raw):
        # At t < 11: mob A (501) is closer -> slot 0 (ptr=8), mob B (502) -> slot 1 (ptr=9).
        # At t >= 11: mob B (502) is closer -> slot 0 (ptr=8), mob A (501) -> slot 1 (ptr=9).
        nearby = (mob_a_near, mob_b_far) if t < 11 else (mob_b_near, mob_a_far)
        tgt_act = TargetAction(kind="Select", spawn_id=501, revision=2) if t == 10 else None
        combat = CombatIntent(
            target=tgt_act,
            auto_attack=True if t == 10 else None,
            ability="Kick" if t == 4 else None,
            posture="Sit" if t == 15 else None,
        )
        frames.append(
            dataclasses.replace(
                f,
                obs=dataclasses.replace(f.obs, nearby=nearby, target=mob_a_near),
                intent=dataclasses.replace(f.intent, combat=combat),
            )
        )

    cfg = BCTrainConfig(burn_in=0, train_len=16, device="cpu", use_bf16=False)
    ep0 = prepare_episode((1, 77, 1), frames, cfg)
    # Second episode (or post-gap segment) with a predicted Sit at tick 0 -> MUST NOT match ep0[15]
    ep1 = prepare_episode((1, 77, 2), frames[:6], cfg)

    kick_idx = 1 + ABILITY_SLOTS.index("Kick")
    # Case A: model picks mob A at tick 12 via its NEW slot index 1 (ptr=9),
    # predicts AttackOn on 10 consecutive ticks 6..15 (10 predictions -> 1 TP, 9 FP),
    # predicts Kick at tick 9 (5 ticks after tick 4 -> TP=1),
    # predicts Sit at ep1 tick 0 (across episode boundary from ep0 tick 15 -> TP=0, FP=1).
    p0 = EpisodeActionPredictions.empty(ep0.length)
    p0.filled[:] = True
    p0.ptr_valid[:] = True
    p0.atk_valid[:] = True
    p0.ab_valid[:] = True
    p0.pos_valid[:] = True
    p0.ptr_pred[12] = TARGET_PTR_ENTITY_OFFSET + 1  # mob A (501, 2) after swap!
    p0.atk_pred[6:16] = 1  # 10 AttackOn predictions around single GT tick 10
    p0.ab_pred[9] = kick_idx  # +5 ticks from GT Kick at tick 4

    p1 = EpisodeActionPredictions.empty(ep1.length)
    p1.filled[:] = True
    p1.ptr_valid[:] = True
    p1.atk_valid[:] = True
    p1.ab_valid[:] = True
    p1.pos_valid[:] = True
    p1.pos_pred[0] = 2  # Sit right after boundary; ep0 GT Sit was at tick 15!

    m_a = compute_tolerant_action_metrics([ep0, ep1], [p0, p1], tolerance_ticks=5)
    assert not any(k.startswith("loco:") for k in m_a)
    # Same creature A at swapped slot index -> matched!
    assert m_a["target:entity"].support == 1
    assert m_a["target:entity"].true_positives == 1
    assert m_a["target:entity"].false_positives == 0
    assert m_a["target:switch"].true_positives == 1
    # 10 consecutive AttackOn predictions -> 1 TP and 9 FP (recall=1.0, precision=0.1)
    assert m_a["auto_attack:AttackOn"].support == 1
    assert m_a["auto_attack:AttackOn"].predicted == 10
    assert m_a["auto_attack:AttackOn"].true_positives == 1
    assert m_a["auto_attack:AttackOn"].false_positives == 9
    assert m_a["auto_attack:AttackOn"].precision == pytest.approx(0.1)
    # Kick 5 ticks later -> matched!
    assert m_a["ability:Kick"].true_positives == 1
    # Sit across episode boundary -> NEVER matched!
    assert m_a["posture:Sit"].support == 1
    assert m_a["posture:Sit"].predicted == 1
    assert m_a["posture:Sit"].true_positives == 0
    assert m_a["posture:Sit"].false_positives == 1

    # Case B: model predicts the SAME list index (slot 0, ptr=8) at tick 12, which is now
    # DIFFERENT creature B (502, 2) -> MUST NOT match creature A (501, 2)!
    p0_wrong = EpisodeActionPredictions.empty(ep0.length)
    p0_wrong.filled[:] = True
    p0_wrong.ptr_valid[:] = True
    p0_wrong.ptr_pred[12] = TARGET_PTR_ENTITY_OFFSET + 0  # mob B (502, 2)!
    m_b = compute_tolerant_action_metrics([ep0], [p0_wrong], tolerance_ticks=5)
    assert m_b["target:entity"].support == 1
    assert m_b["target:entity"].predicted == 1
    assert m_b["target:entity"].true_positives == 0
    assert m_b["target:entity"].false_positives == 1

    # Case C: internal recurrent_reset at tick 5 blocks matching GT Kick at tick 4 with pred tick 5
    ep0_reset = dataclasses.replace(
        ep0,
        recurrent_reset=np.array([t in (0, 5) for t in range(ep0.length)], dtype=np.bool_),
    )
    p0_reset = EpisodeActionPredictions.empty(ep0.length)
    p0_reset.filled[:] = True
    p0_reset.ab_valid[:] = True
    p0_reset.ab_pred[5] = kick_idx
    m_c = compute_tolerant_action_metrics([ep0_reset], [p0_reset], tolerance_ticks=5)
    assert m_c["ability:Kick"].true_positives == 0
    assert m_c["ability:Kick"].false_positives == 1


def test_simple_baseline_causality_priority_barrier_and_roles() -> None:
    """Simple baseline is strictly causal, prefers attacking-me nearest mob, and obeys barriers."""
    from eq_agent_trainer.constants import ABILITY_SLOTS
    from eq_agent_trainer.contract import GoalDirective
    from eq_agent_trainer.featurizer import (
        TARGET_PTR_ASSIST_OFFSET,
        TARGET_PTR_ENTITY_OFFSET,
    )
    from tests.synthetic_fixtures import make_actor, make_group_obs

    # 1. is_permitted_opponent filters kind, attackable, goal_authorized, and posture
    assert is_permitted_opponent(make_actor(kind="Npc", attackable=True, goal_authorized=True))
    assert not is_permitted_opponent(
        make_actor(kind="Player", attackable=True, goal_authorized=True)
    )
    assert not is_permitted_opponent(make_actor(kind="Npc", attackable=False, goal_authorized=True))
    assert not is_permitted_opponent(make_actor(kind="Npc", attackable=True, goal_authorized=False))
    assert not is_permitted_opponent(
        make_actor(kind="Npc", attackable=True, goal_authorized=True, posture="Dead")
    )

    # 2. Target priority: attacking-me permitted NPC beats closer non-attacking permitted NPC,
    #    and ignores closer non-permitted NPC. Target-mutation barrier blocks AttackOn/Ability.
    base_obs = make_solo_obs(tick_ms=1000, auto_attack_on=False)
    close_unauth = make_actor(
        spawn_id=300, revision=1, distance=3.0, attackable=False, goal_authorized=False
    )
    near_idle = make_actor(
        spawn_id=301, revision=1, distance=8.0, is_hitting_me=False, goal_authorized=True
    )
    far_attacker = make_actor(
        spawn_id=302, revision=1, distance=12.0, is_hitting_me=True, goal_authorized=True
    )
    obs_pick_attacker = dataclasses.replace(
        base_obs,
        target=None,
        nearby=(close_unauth, near_idle, far_attacker),
    )
    feat_a = featurize_observation(obs_pick_attacker)
    pred_a = predict_simple_baseline_tick(
        obs_pick_attacker, feat_a.ordered_entities, feat_a.ordered_group, feat_a.masks
    )
    # Ordered by distance: [300 (idx 0), 301 (idx 1), 302 (idx 2)] -> picks attacker 302 (idx 2)
    assert pred_a.target_ptr == TARGET_PTR_ENTITY_OFFSET + 2
    assert pred_a.auto_attack == 0  # barrier blocks AttackOn
    assert pred_a.ability == 0  # barrier blocks abilities
    assert pred_a.locomotion_mode == 0  # no living target yet

    # When neither permitted NPC is hitting me, pick the closer permitted NPC (301, idx 1)
    far_idle = dataclasses.replace(far_attacker, is_hitting_me=False)
    obs_pick_nearest = dataclasses.replace(
        base_obs,
        target=None,
        nearby=(close_unauth, near_idle, far_idle),
    )
    feat_n = featurize_observation(obs_pick_nearest)
    pred_n = predict_simple_baseline_tick(
        obs_pick_nearest, feat_n.ordered_entities, feat_n.ordered_group, feat_n.masks
    )
    assert pred_n.target_ptr == TARGET_PTR_ENTITY_OFFSET + 1

    # Even on a target-switch tick, AttackOff stays unmasked when auto_attack_on without valid tgt
    obs_atk_off = dataclasses.replace(
        obs_pick_attacker,
        self_state=dataclasses.replace(obs_pick_attacker.self_state, auto_attack_on=True),
    )
    feat_ao = featurize_observation(obs_atk_off)
    pred_ao = predict_simple_baseline_tick(
        obs_atk_off, feat_ao.ordered_entities, feat_ao.ordered_group, feat_ao.masks
    )
    assert pred_ao.target_ptr == TARGET_PTR_ENTITY_OFFSET + 2
    assert pred_ao.auto_attack == 2  # AttackOff allowed despite target_changed=True

    # Target-mutation barrier proof: switching away from a living attackable unauthorized target
    # in melee range (where Kick & AttackOn are unmasked in pre_barrier_masks) must mask both!
    unauth_melee_tgt = make_actor(
        spawn_id=305,
        revision=1,
        distance=5.0,
        attackable=True,
        goal_authorized=False,
        in_melee_range=True,
    )
    obs_barrier = dataclasses.replace(
        base_obs,
        target=unauth_melee_tgt,
        nearby=(unauth_melee_tgt, far_attacker),
    )
    feat_bar = featurize_observation(obs_barrier)
    assert bool(feat_bar.masks.ability[1 + ABILITY_SLOTS.index("Kick")]) is True
    assert bool(feat_bar.masks.auto_attack[1]) is True
    pred_bar = predict_simple_baseline_tick(
        obs_barrier, feat_bar.ordered_entities, feat_bar.ordered_group, feat_bar.masks
    )
    assert pred_bar.target_ptr == TARGET_PTR_ENTITY_OFFSET + 1  # switches to far_attacker (302)
    assert pred_bar.ability == 0  # blocked ONLY by target_changed=True barrier!
    assert pred_bar.auto_attack == 0  # blocked ONLY by target_changed=True barrier!

    # 3. Living permitted target: NoChange, StickTarget, AttackOn, Kick (or Taunt if hitting ally)
    feat_fight = featurize_observation(base_obs)
    pred_fight = predict_simple_baseline_tick(
        base_obs, feat_fight.ordered_entities, feat_fight.ordered_group, feat_fight.masks
    )
    assert pred_fight.target_ptr == 0
    assert pred_fight.locomotion_mode == 2  # StickTarget
    assert pred_fight.auto_attack == 1  # AttackOn
    assert pred_fight.ability == 1 + ABILITY_SLOTS.index("Kick")

    assert base_obs.target is not None
    kick_idx = 1 + ABILITY_SLOTS.index("Kick")
    # Taunt fires ONLY for MainTank when target is hitting a groupmate and NOT hitting me
    obs_taunt = dataclasses.replace(
        base_obs,
        goal=dataclasses.replace(base_obs.goal, role="MainTank"),
        target=dataclasses.replace(base_obs.target, hitting_group_member=105, is_hitting_me=False),
    )
    feat_t = featurize_observation(obs_taunt)
    pred_t = predict_simple_baseline_tick(
        obs_taunt, feat_t.ordered_entities, feat_t.ordered_group, feat_t.masks
    )
    assert pred_t.ability == TAUNT_ABILITY_LABEL

    # MeleeDps / Solo must NOT Taunt when target hits a groupmate (falls through to Kick)
    for non_tank_role in ("MeleeDps", "Solo"):
        obs_non_tank = dataclasses.replace(
            obs_taunt, goal=dataclasses.replace(obs_taunt.goal, role=non_tank_role)
        )
        feat_nt = featurize_observation(obs_non_tank)
        pred_nt = predict_simple_baseline_tick(
            obs_non_tank, feat_nt.ordered_entities, feat_nt.ordered_group, feat_nt.masks
        )
        assert pred_nt.ability == kick_idx

    # MainTank must NOT Taunt when target is already hitting me (falls through to Kick)
    obs_hitting_tank = dataclasses.replace(
        obs_taunt,
        target=dataclasses.replace(base_obs.target, hitting_group_member=105, is_hitting_me=True),
    )
    feat_ht = featurize_observation(obs_hitting_tank)
    pred_ht = predict_simple_baseline_tick(
        obs_hitting_tank, feat_ht.ordered_entities, feat_ht.ordered_group, feat_ht.masks
    )
    assert pred_ht.ability == kick_idx

    # 4. AssistMember & EngageTarget target selection
    grp_obs = dataclasses.replace(make_group_obs(tick_ms=2000), target=None)
    feat_g = featurize_observation(grp_obs)
    pred_g = predict_simple_baseline_tick(
        grp_obs, feat_g.ordered_entities, feat_g.ordered_group, feat_g.masks
    )
    assist_idx = next(
        i
        for i, m in enumerate(feat_g.ordered_group)
        if m.spawn_id == grp_obs.goal.member_spawn_id and m.revision == grp_obs.goal.member_revision
    )
    assert pred_g.target_ptr == TARGET_PTR_ASSIST_OFFSET + assist_idx

    engage_obs = dataclasses.replace(
        obs_pick_attacker,
        goal=GoalDirective(kind="EngageTarget", spawn_id=301, revision=1, role="Solo"),
    )
    feat_e = featurize_observation(engage_obs)
    pred_e = predict_simple_baseline_tick(
        engage_obs, feat_e.ordered_entities, feat_e.ordered_group, feat_e.masks
    )
    assert pred_e.target_ptr == TARGET_PTR_ENTITY_OFFSET + 1  # goal subject 301 over attacker 302

    # 5. Rest -> Sit & AttackOff; Sitting on HoldCamp -> Stand; outside HoldCamp radius -> Navigate
    rest_obs = dataclasses.replace(
        base_obs,
        goal=GoalDirective(kind="Rest", target_hp_pct=95),
        target=None,
        nearby=(),
        self_state=dataclasses.replace(
            base_obs.self_state, hp_pct=50, posture="Standing", auto_attack_on=False
        ),
    )
    feat_r = featurize_observation(rest_obs)
    pred_r = predict_simple_baseline_tick(
        rest_obs, feat_r.ordered_entities, feat_r.ordered_group, feat_r.masks
    )
    assert pred_r.posture == 2  # Sit
    assert pred_r.locomotion_mode == 0  # Idle

    sit_combat_obs = dataclasses.replace(
        base_obs,
        target=None,
        nearby=(),
        self_state=dataclasses.replace(base_obs.self_state, posture="Sitting"),
    )
    feat_sc = featurize_observation(sit_combat_obs)
    pred_sc = predict_simple_baseline_tick(
        sit_combat_obs, feat_sc.ordered_entities, feat_sc.ordered_group, feat_sc.masks
    )
    assert pred_sc.posture == 1  # Stand

    far_camp_obs = dataclasses.replace(
        base_obs,
        target=None,
        nearby=(),
        self_state=dataclasses.replace(base_obs.self_state, pos=(200.0, 200.0, 0.0)),
    )
    feat_fc = featurize_observation(far_camp_obs)
    pred_fc = predict_simple_baseline_tick(
        far_camp_obs, feat_fc.ordered_entities, feat_fc.ordered_group, feat_fc.masks
    )
    assert pred_fc.locomotion_mode == 3  # NavigateToGoal outside HoldCamp radius

    # 6. Strict causality: altering recorded frame.intent NEVER changes ep.baseline_preds
    heur = TrajectorySource(kind="Heuristic")
    raw = _make_sourced_episode(agent_id=1, session_id=88, episode_id=1, sources=[heur] * 4)
    altered = [
        dataclasses.replace(
            f,
            intent=AgentIntent(
                locomotion=LocomotionIntent(kind="Idle"),
                combat=CombatIntent(target=TargetAction(kind="Clear"), auto_attack=False),
            ),
        )
        for f in raw
    ]
    cfg = BCTrainConfig(burn_in=0, train_len=4, device="cpu", use_bf16=False)
    ep_a = prepare_episode((1, 88, 1), raw, cfg)
    ep_b = prepare_episode((1, 88, 1), altered, cfg)
    assert ep_a.baseline_preds is not None and ep_b.baseline_preds is not None
    assert ep_a.baseline_preds.mode_pred.tolist() == ep_b.baseline_preds.mode_pred.tolist()
    assert ep_a.baseline_preds.ptr_pred.tolist() == ep_b.baseline_preds.ptr_pred.tolist()
    assert ep_a.baseline_preds.atk_pred.tolist() == ep_b.baseline_preds.atk_pred.tolist()
    assert ep_a.baseline_preds.ab_pred.tolist() == ep_b.baseline_preds.ab_pred.tolist()
    assert ep_a.baseline_preds.pos_pred.tolist() == ep_b.baseline_preds.pos_pred.tolist()


def test_multi_target_choice_and_baseline_side_by_side_metrics(tmp_path: Path) -> None:
    """`target:choice_multi` excludes single-opponent ticks; baseline aligns beside model."""
    import json

    from eq_agent_trainer.featurizer import TARGET_PTR_ENTITY_OFFSET
    from tests.synthetic_fixtures import make_actor

    heur = TrajectorySource(kind="Heuristic")
    mob_solo = make_actor(
        spawn_id=601, revision=1, distance=8.0, is_hitting_me=False, goal_authorized=True
    )
    dead_npc = make_actor(
        spawn_id=602,
        revision=1,
        distance=6.0,
        posture="Dead",
        attackable=True,
        goal_authorized=True,
    )
    unauth_npc = make_actor(
        spawn_id=603,
        revision=1,
        distance=5.0,
        attackable=False,
        goal_authorized=False,
    )
    mob_a_near = make_actor(
        spawn_id=610, revision=2, distance=8.0, is_hitting_me=False, goal_authorized=True
    )
    mob_b_attacker_far = make_actor(
        spawn_id=611, revision=2, distance=12.0, is_hitting_me=True, goal_authorized=True
    )
    mob_b_attacker_near = make_actor(
        spawn_id=611, revision=2, distance=7.0, is_hitting_me=True, goal_authorized=True
    )
    mob_a_far = make_actor(
        spawn_id=610, revision=2, distance=13.0, is_hitting_me=False, goal_authorized=True
    )

    def _make_choice_episode(ep_id: int) -> list[TrajectoryFrame]:
        raw = _make_sourced_episode(agent_id=1, session_id=91, episode_id=ep_id, sources=[heur] * 8)
        out: list[TrajectoryFrame] = []
        for t, f in enumerate(raw):
            if t < 4:
                # Only 1 permitted living NPC (601); 602 is Dead, 603 is unauth -> NOT multi!
                nearby = (unauth_npc, dead_npc, mob_solo)
                tgt = None if t == 1 else mob_solo
                tgt_act = TargetAction(kind="Select", spawn_id=601, revision=1) if t == 1 else None
            elif t < 6:
                # 2 permitted living NPCs (610 near idle, 611 far attacker) -> multi_target_choice!
                nearby = (mob_a_near, mob_b_attacker_far)
                tgt = None if t == 4 else mob_b_attacker_far
                tgt_act = TargetAction(kind="Select", spawn_id=611, revision=2) if t == 4 else None
            else:
                # Same 2 permitted NPCs with swapped distance order (611 now slot 0, 610 now slot 1)
                nearby = (mob_b_attacker_near, mob_a_far)
                tgt = mob_b_attacker_near
                tgt_act = None
            obs = dataclasses.replace(
                f.obs,
                target=tgt,
                nearby=nearby,
                self_state=dataclasses.replace(
                    f.obs.self_state, auto_attack_on=(tgt is not None), posture="Standing"
                ),
            )
            loco = (
                LocomotionIntent(
                    kind="StickTarget",
                    spawn_id=tgt.spawn_id,
                    revision=tgt.revision,
                    desired_range=8.0,
                )
                if tgt is not None
                else LocomotionIntent(kind="Idle")
            )
            out.append(
                dataclasses.replace(
                    f,
                    obs=obs,
                    intent=AgentIntent(locomotion=loco, combat=CombatIntent(target=tgt_act)),
                    applied_steer=(0.0, 0.0, 0.0),
                )
            )
        return out

    cfg = BCTrainConfig(
        burn_in=0,
        train_len=8,
        window_stride=8,
        batch_size=2,
        epochs=1,
        val_fraction=0.5,
        device="cpu",
        use_bf16=False,
        enable_tensorboard=False,
        allow_steer=False,
    )
    ep1 = prepare_episode((1, 91, 1), _make_choice_episode(1), cfg)
    assert ep1.multi_target_choice is not None
    assert ep1.multi_target_choice.tolist() == [False, False, False, False, True, True, True, True]

    # Exact & ±5-tick tolerant checks on EpisodeActionPredictions:
    # Predict mob_b (611, 2) 2 ticks late (t=6) at its swapped slot 0 -> tol5 hits, exact misses!
    pred_late_right = EpisodeActionPredictions.empty(ep1.length)
    pred_late_right.filled[:] = True
    pred_late_right.mode_valid[:] = True
    pred_late_right.ptr_valid[:] = True
    pred_late_right.ptr_pred[1] = TARGET_PTR_ENTITY_OFFSET + 2  # single-candidate switch (601)
    pred_late_right.ptr_pred[6] = TARGET_PTR_ENTITY_OFFSET + 0  # mob_b (611, 2) after swap!

    exact_m = compute_exact_action_metrics([ep1], [pred_late_right])
    tol5_m = compute_tolerant_action_metrics([ep1], [pred_late_right], tolerance_ticks=5)
    # target:switch has support=2 (t=1 single + t=4 multi); choice_multi has support=1 (t=4 only)
    assert exact_m["target:switch"].support == 2
    assert exact_m["target:choice_multi"].support == 1
    assert exact_m["target:choice_multi"].true_positives == 0
    assert exact_m["target:choice_multi"].false_positives == 1
    assert tol5_m["target:choice_multi"].support == 1
    assert tol5_m["target:choice_multi"].true_positives == 1
    assert tol5_m["target:choice_multi"].false_positives == 0

    # Picking the WRONG creature (mob_a at old slot 1) at t=6 must NOT match in tol5!
    pred_late_wrong = EpisodeActionPredictions.empty(ep1.length)
    pred_late_wrong.filled[:] = True
    pred_late_wrong.ptr_valid[:] = True
    pred_late_wrong.ptr_pred[6] = TARGET_PTR_ENTITY_OFFSET + 1  # mob_a (610, 2)
    tol5_wrong = compute_tolerant_action_metrics([ep1], [pred_late_wrong], tolerance_ticks=5)
    assert tol5_wrong["target:choice_multi"].support == 1
    assert tol5_wrong["target:choice_multi"].true_positives == 0
    assert tol5_wrong["target:choice_multi"].false_positives == 1

    # End-to-end train_bc writes baseline_action_metrics (+ tol5) & choice_multi to metrics.json
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    rec_path = tmp_path / "choice_multi.eqtraj"
    _write_clean_eqtraj(rec_path, header, [*_make_choice_episode(1), *_make_choice_episode(2)])
    res = train_bc([rec_path], tmp_path / "choice_run", cfg)

    val_m = res.best_val_metrics
    assert val_m.action_metrics["target:switch"].support == 2
    assert val_m.action_metrics["target:choice_multi"].support == 1
    assert val_m.baseline_action_metrics["target:switch"].support == 2
    assert val_m.baseline_action_metrics["target:switch"].true_positives == 2
    assert val_m.baseline_action_metrics["target:switch"].false_positives == 0
    assert val_m.baseline_action_metrics["target:choice_multi"].support == 1
    assert val_m.baseline_action_metrics["target:choice_multi"].true_positives == 1
    assert val_m.baseline_action_metrics["target:choice_multi"].false_positives == 0
    assert val_m.baseline_action_metrics_tol5["target:choice_multi"].true_positives == 1

    # Baseline support matches model support identically on every exact & tol5 key on held-out val
    for k, m_cls in val_m.action_metrics.items():
        assert val_m.baseline_action_metrics[k].support == m_cls.support
    for k, m_cls in val_m.action_metrics_tol5.items():
        assert val_m.baseline_action_metrics_tol5[k].support == m_cls.support

    saved = json.loads((res.run_dir / "metrics.json").read_text(encoding="utf-8"))
    for split_key in ("final_train_metrics", "best_val_metrics"):
        assert "target:choice_multi" in saved[split_key]["action_metrics"]
        assert "target:choice_multi" in saved[split_key]["action_metrics_tol5"]
        assert "target:choice_multi" in saved[split_key]["baseline_action_metrics"]
        assert "target:choice_multi" in saved[split_key]["baseline_action_metrics_tol5"]
        assert "loco:StickTarget" in saved[split_key]["baseline_action_metrics"]
        assert not any(
            k.startswith("loco:") for k in saved[split_key]["baseline_action_metrics_tol5"]
        )

    table = format_action_metrics_comparison(val_m)
    assert "target:choice_multi" in table
    assert "model=" in table
    assert "base=" in table


def test_eval_uses_model_own_target_mutation_barrier() -> None:
    """Eval decodes combat heads under the model's own target-change barrier, not the label's."""
    from eq_agent_trainer.constants import ABILITY_SLOTS
    from eq_agent_trainer.train_bc import evaluate_bc
    from tests.synthetic_fixtures import make_actor

    kick_idx = 1 + ABILITY_SLOTS.index("Kick")
    heur = TrajectorySource(kind="Heuristic")
    mob_a = make_actor(
        spawn_id=701,
        revision=1,
        distance=6.0,
        attackable=True,
        goal_authorized=True,
        in_melee_range=True,
    )
    mob_b = make_actor(
        spawn_id=702,
        revision=1,
        distance=10.0,
        attackable=True,
        goal_authorized=True,
        in_melee_range=True,
    )
    raw = _make_sourced_episode(agent_id=1, session_id=95, episode_id=1, sources=[heur] * 3)
    # Tick 0: recorded switches target (mob_a -> mob_b), so recorded AttackOn=NoOp & Kick=NoOp.
    # Tick 1: recorded keeps target (mob_a), fires AttackOn & Kick (auto_attack_on=False).
    # Tick 2: recorded keeps target (mob_a) with auto_attack_on=True and fires AttackOff.
    frames: list[TrajectoryFrame] = []
    for t, f in enumerate(raw):
        obs = dataclasses.replace(
            f.obs,
            target=mob_a,
            nearby=(mob_a, mob_b),
            self_state=dataclasses.replace(
                f.obs.self_state,
                auto_attack_on=(t == 2),
                posture="Standing",
            ),
        )
        if t == 0:
            combat = CombatIntent(target=TargetAction(kind="Select", spawn_id=702, revision=1))
        elif t == 1:
            combat = CombatIntent(auto_attack=True, ability="Kick")
        else:
            combat = CombatIntent(auto_attack=False)
        frames.append(
            dataclasses.replace(
                f,
                obs=obs,
                intent=dataclasses.replace(f.intent, combat=combat),
            )
        )

    cfg = BCTrainConfig(burn_in=0, train_len=3, batch_size=1, device="cpu", use_bf16=False)
    ep = prepare_episode((1, 95, 1), frames, cfg)
    windows = [(0, 0)]

    # Case 1: Model NEVER switches target (ptr=NoChange), always wants AttackOn + Kick.
    # On tick 0 (where recorded switched), the model's own barrier is NOT triggered, so its
    # AttackOn and Kick logits MUST fire as false positives instead of being hidden by the label!
    m_no_switch = TacticalPolicyNet()
    with torch.no_grad():
        for head in (
            m_no_switch.locomotion_mode_head,
            m_no_switch.target_fixed_head,
            m_no_switch.auto_attack_head,
            m_no_switch.ability_head,
            m_no_switch.posture_head,
        ):
            head.weight.zero_()
            head.bias.zero_()
        m_no_switch.target_query_proj.weight.zero_()
        m_no_switch.target_query_proj.bias.zero_()
        m_no_switch.target_fixed_head.bias[0] = 20.0  # NoChange on all 3 ticks
        m_no_switch.auto_attack_head.bias[1] = 20.0  # AttackOn whenever unmasked
        m_no_switch.ability_head.bias[kick_idx] = 20.0  # Kick whenever unmasked

    ev_no_switch = evaluate_bc(m_no_switch, [ep], windows, cfg, torch.device("cpu"))
    # Tick 0 FP + Tick 1 TP -> predicted=2, tp=1, fp=1 on AttackOn!
    assert ev_no_switch.action_metrics["auto_attack:AttackOn"].support == 1
    assert ev_no_switch.action_metrics["auto_attack:AttackOn"].predicted == 2
    assert ev_no_switch.action_metrics["auto_attack:AttackOn"].true_positives == 1
    assert ev_no_switch.action_metrics["auto_attack:AttackOn"].false_positives == 1
    # Tick 0 FP + Tick 1 TP + Tick 2 FP -> predicted=3, tp=1, fp=2 on Kick!
    assert ev_no_switch.action_metrics["ability:Kick"].support == 1
    assert ev_no_switch.action_metrics["ability:Kick"].predicted == 3
    assert ev_no_switch.action_metrics["ability:Kick"].true_positives == 1
    assert ev_no_switch.action_metrics["ability:Kick"].false_positives == 2

    # Case 2: Model ALWAYS clears target (ptr=Clear -> own target_changed=True on every tick),
    # while strongly preferring AttackOn (on t=0,1), AttackOff (on t=2), and Kick (all ticks).
    # Own barrier MUST block AttackOn & Kick on tick 1 (causing misses!), while leaving AttackOff
    # unmasked on tick 2 (matching live serving)!
    m_always_switch = TacticalPolicyNet()
    with torch.no_grad():
        for head in (
            m_always_switch.locomotion_mode_head,
            m_always_switch.target_fixed_head,
            m_always_switch.auto_attack_head,
            m_always_switch.ability_head,
            m_always_switch.posture_head,
        ):
            head.weight.zero_()
            head.bias.zero_()
        m_always_switch.target_query_proj.weight.zero_()
        m_always_switch.target_query_proj.bias.zero_()
        m_always_switch.target_fixed_head.bias[1] = 20.0  # ClearTarget -> target_changed=True
        m_always_switch.auto_attack_head.bias[1] = 20.0  # AttackOn
        m_always_switch.auto_attack_head.bias[2] = 15.0  # AttackOff (wins when AttackOn masked)
        m_always_switch.ability_head.bias[kick_idx] = 20.0  # Kick

    ev_switch = evaluate_bc(m_always_switch, [ep], windows, cfg, torch.device("cpu"))
    assert ev_switch.action_metrics["auto_attack:AttackOn"].support == 1
    assert ev_switch.action_metrics["auto_attack:AttackOn"].predicted == 0
    assert ev_switch.action_metrics["auto_attack:AttackOn"].true_positives == 0
    assert ev_switch.action_metrics["ability:Kick"].support == 1
    assert ev_switch.action_metrics["ability:Kick"].predicted == 0
    assert ev_switch.action_metrics["ability:Kick"].true_positives == 0
    # AttackOff MUST remain unmasked even when the model switches targets!
    assert ev_switch.action_metrics["auto_attack:AttackOff"].support == 1
    assert ev_switch.action_metrics["auto_attack:AttackOff"].predicted == 1
    assert ev_switch.action_metrics["auto_attack:AttackOff"].true_positives == 1


def test_rev3_solo_only_mix_with_rev4_group_and_saved_mask_stuck_roundtrip(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Rev-3 solo mixes with rev-4 group, rev-3 group is refused, and `mask_stuck` persists."""
    import numpy as np

    from eq_agent_trainer.constants import SOLO_COMPAT_OBSERVATION_REVISION
    from eq_agent_trainer.contract import AgentStepInput, GoalDirective, TickBatch
    from eq_agent_trainer.ipc_server import StepInferenceRecord
    from eq_agent_trainer.model import save_policy_weights
    from tests.synthetic_fixtures import make_group_obs

    heur = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )

    # 1. Rev-3 solo recording with stuck=True on half its ticks
    solo_raw = _make_sourced_episode(agent_id=1, session_id=801, episode_id=1, sources=[heur] * 6)
    solo_frames = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                self_state=dataclasses.replace(f.obs.self_state, stuck=(t % 2 == 1)),
            ),
        )
        for t, f in enumerate(solo_raw)
    ]
    rev3_solo_path = tmp_path / "rev3_solo.eqtraj"
    n_s = write_eqtraj(rev3_solo_path, header, solo_frames)
    write_recording_report(
        rev3_solo_path,
        RecordingReport(
            frames=n_s,
            bytes=rev3_solo_path.stat().st_size,
            lost=0,
            observation_revision=SOLO_COMPAT_OBSERVATION_REVISION,
        ),
    )

    # 2. Group recording frames (used both as invalid rev-3 and valid rev-4)
    def _make_group_frames(session_id: int) -> list[TrajectoryFrame]:
        base = _make_sourced_episode(
            agent_id=2, session_id=session_id, episode_id=1, sources=[heur] * 6
        )
        out: list[TrajectoryFrame] = []
        for t, f in enumerate(base):
            g_obs = dataclasses.replace(
                make_group_obs(tick_ms=1000 + t * 100),
                self_state=dataclasses.replace(
                    make_group_obs(tick_ms=1000 + t * 100).self_state,
                    pos=(10.0 + t * 0.5, 20.0, 0.0),
                    vel=(5.0, 0.0, 0.0),
                    stuck=False,
                ),
            )
            out.append(dataclasses.replace(f, obs=g_obs))
        return out

    rev3_group_path = tmp_path / "rev3_group.eqtraj"
    n_g3 = write_eqtraj(rev3_group_path, header, _make_group_frames(session_id=802))
    write_recording_report(
        rev3_group_path,
        RecordingReport(
            frames=n_g3,
            bytes=rev3_group_path.stat().st_size,
            lost=0,
            observation_revision=SOLO_COMPAT_OBSERVATION_REVISION,
        ),
    )

    # Rev-3 with empty roster but group role (MainTank) must also be refused
    rev3_role_frames = [
        dataclasses.replace(
            f,
            obs=dataclasses.replace(
                f.obs,
                goal=GoalDirective(kind="HoldCamp", x=15.0, y=25.0, z=0.0, role="MainTank"),
            ),
        )
        for f in solo_frames
    ]
    rev3_role_path = tmp_path / "rev3_role.eqtraj"
    n_r3 = write_eqtraj(rev3_role_path, header, rev3_role_frames)
    write_recording_report(
        rev3_role_path,
        RecordingReport(
            frames=n_r3,
            bytes=rev3_role_path.stat().st_size,
            lost=0,
            observation_revision=SOLO_COMPAT_OBSERVATION_REVISION,
        ),
    )

    rev4_group_path = tmp_path / "rev4_group.eqtraj"
    n_g4 = write_eqtraj(rev4_group_path, header, _make_group_frames(session_id=803))
    write_recording_report(
        rev4_group_path,
        RecordingReport(
            frames=n_g4,
            bytes=rev4_group_path.stat().st_size,
            lost=0,
            observation_revision=OBSERVATION_REVISION,
        ),
    )

    cfg = BCTrainConfig(
        burn_in=1,
        train_len=3,
        window_stride=2,
        batch_size=2,
        epochs=1,
        val_fraction=0.5,
        device="cpu",
        use_bf16=False,
        enable_tensorboard=False,
    )

    # A. Revision 3 with group roster or group role is refused with a clear message
    with pytest.raises(ValueError, match=r"observation_revision=3.*group.*solo"):
        load_episodes_from_paths([rev3_group_path], cfg)
    with pytest.raises(ValueError, match=r"observation_revision=3.*group.*solo"):
        load_episodes_from_paths([rev3_role_path], cfg)
    with pytest.raises(ValueError, match=r"mask_stuck=True"):
        load_episodes_from_paths(
            [rev3_solo_path], cfg, featurizer_config=FeaturizerConfig(mask_stuck=False)
        )

    # B. Mixed rev-3 solo + rev-4 group loads cleanly with stuck blanked on all ticks
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        mixed_eps = load_episodes_from_paths([rev3_solo_path, rev4_group_path], cfg)
    assert [ep.key for ep in mixed_eps] == [(1, 801, 1), (2, 803, 1)]
    assert not [r for r in caplog.records if r.levelno >= logging.WARNING]
    for ep in mixed_eps:
        assert np.all(ep.self_vec[:, 6] == 0.0)

    # C. Training saves mask_stuck=True in featurizer_config.json & checkpoint, and serving loads it
    res = train_bc([rev3_solo_path, rev4_group_path], tmp_path / "mixed_run", cfg)
    saved_fcfg = FeaturizerConfig.load_json(res.run_dir / "featurizer_config.json")
    assert saved_fcfg.mask_stuck is True
    _, _, ckpt_fcfg = unpack_policy_checkpoint_metadata(
        torch.load(res.best_checkpoint, map_location="cpu", weights_only=True)
    )
    assert ckpt_fcfg is not None and ckpt_fcfg.mask_stuck is True

    recorded: list[StepInferenceRecord] = []
    engine = load_engine_from_checkpoint(res.best_checkpoint, device="cpu", deterministic=True)
    engine.step_callback = recorded.extend
    assert engine.featurizer_config.mask_stuck is True

    obs_off = dataclasses.replace(
        make_solo_obs(tick_ms=1000),
        self_state=dataclasses.replace(make_solo_obs(tick_ms=1000).self_state, stuck=False),
    )
    obs_on = dataclasses.replace(
        obs_off,
        self_state=dataclasses.replace(obs_off.self_state, stuck=True),
    )
    rep_off = engine.step_batch(
        1,
        TickBatch(
            protocol_version=1,
            schema_version=OBS_SCHEMA_VERSION,
            batch_tick_id=1,
            steps=(
                AgentStepInput(
                    agent_id=1,
                    session_id=900,
                    control_epoch=1,
                    episode_id=1,
                    tick_id=1,
                    episode_reset=True,
                    recurrent_reset=True,
                    prev_tick_fallback=False,
                    obs=obs_off,
                ),
            ),
        ),
    )
    rep_on = engine.step_batch(
        1,
        TickBatch(
            protocol_version=1,
            schema_version=OBS_SCHEMA_VERSION,
            batch_tick_id=2,
            steps=(
                AgentStepInput(
                    agent_id=1,
                    session_id=901,
                    control_epoch=1,
                    episode_id=1,
                    tick_id=2,
                    episode_reset=True,
                    recurrent_reset=True,
                    prev_tick_fallback=False,
                    obs=obs_on,
                ),
            ),
        ),
    )
    assert len(recorded) == 2
    assert recorded[0].featurized.self_vec[6] == 0.0
    assert recorded[1].featurized.self_vec[6] == 0.0
    np.testing.assert_array_equal(recorded[0].featurized.self_vec, recorded[1].featurized.self_vec)
    assert rep_off.actions[0].intent == rep_on.actions[0].intent

    # D. Non-default mask_stuck=False also round-trips (both embedded and sibling JSON)
    emb_path = tmp_path / "unmasked_embedded.pt"
    save_policy_weights(
        TacticalPolicyNet(),
        emb_path,
        policy_version=2,
        featurizer_config=FeaturizerConfig(mask_stuck=False),
    )
    eng_emb = load_engine_from_checkpoint(emb_path, device="cpu", deterministic=True)
    assert eng_emb.featurizer_config.mask_stuck is False

    sib_dir = tmp_path / "sibling_run"
    sib_dir.mkdir()
    sib_ckpt = sib_dir / "model_best.pt"
    torch.save(TacticalPolicyNet().state_dict(), sib_ckpt)
    FeaturizerConfig(mask_stuck=False).save_json(sib_dir / "featurizer_config.json")
    eng_sib = load_engine_from_checkpoint(sib_ckpt, device="cpu", deterministic=True)
    assert eng_sib.featurizer_config.mask_stuck is False


def test_group_split_stretch_and_file_modes_keep_groupmates_together(tmp_path: Path) -> None:
    """`stretch` and `file` group split modes keep all party members of a held-out unit together."""
    from eq_agent_trainer.constants import SOLO_COMPAT_OBSERVATION_REVISION
    from eq_agent_trainer.train_bc import split_prepared_episodes
    from tests.synthetic_fixtures import make_group_obs

    # Config & CLI validation
    with pytest.raises(ValueError, match="group_split_mode"):
        BCTrainConfig(group_split_mode="invalid")
    with pytest.raises(ValueError, match="group_stretch_sec"):
        BCTrainConfig(group_stretch_sec=0.0)
    parsed_s = build_arg_parser().parse_args(
        [
            "--dataset",
            "a.eqtraj",
            "--run-dir",
            "out",
            "--group-split",
            "stretch",
            "--group-stretch-sec",
            "180",
        ]
    )
    assert parsed_s.group_split == "stretch"
    assert parsed_s.group_stretch_sec == pytest.approx(180.0)
    parsed_f = build_arg_parser().parse_args(
        ["--dataset", "a.eqtraj", "--run-dir", "out", "--group-split", "file"]
    )
    assert parsed_f.group_split == "file"

    heur = TrajectorySource(kind="Heuristic")
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )

    def _make_group_file(path: Path, session_base: int) -> None:
        frames: list[TrajectoryFrame] = []
        for slot in (1, 2):
            base = _make_sourced_episode(
                agent_id=slot, session_id=session_base + slot, episode_id=1, sources=[heur] * 20
            )
            for t, f in enumerate(base):
                # Slot 2 logged in 700 ms later, and `tick_ms` counts from its own launch.
                raw_g = make_group_obs(tick_ms=1000 + t * 100 - (slot - 1) * 700)
                g_obs = dataclasses.replace(
                    raw_g,
                    self_state=dataclasses.replace(
                        raw_g.self_state,
                        pos=(10.0 + t * 0.5, 20.0, 0.0),
                        vel=(5.0, 0.0, 0.0),
                        stuck=False,
                    ),
                )
                frames.append(dataclasses.replace(f, obs=g_obs))
        # The host writes one frame per slot and decision, so the slots alternate.
        frames.sort(key=lambda f: (f.tick_id, f.agent_id))
        _write_clean_eqtraj(path, header, frames)

    grp_a = tmp_path / "grp_a.eqtraj"
    grp_b = tmp_path / "grp_b.eqtraj"
    _make_group_file(grp_a, session_base=900)
    _make_group_file(grp_b, session_base=910)

    # Also include a rev-3 solo file with 2 episodes to verify solo still splits by episode
    solo_path = tmp_path / "solo.eqtraj"
    solo_frames = [
        *_make_sourced_episode(agent_id=5, session_id=950, episode_id=1, sources=[heur] * 6),
        *_make_sourced_episode(agent_id=5, session_id=950, episode_id=2, sources=[heur] * 6),
    ]
    n_solo = write_eqtraj(solo_path, header, solo_frames)
    write_recording_report(
        solo_path,
        RecordingReport(
            frames=n_solo,
            bytes=solo_path.stat().st_size,
            lost=0,
            observation_revision=SOLO_COMPAT_OBSERVATION_REVISION,
        ),
    )

    # 1. Mode "stretch" (0.5 s = 5 ticks per stretch -> 4 stretches per group file = 8 group units)
    cfg_stretch = BCTrainConfig(
        burn_in=1,
        train_len=4,
        val_fraction=0.25,
        seed=42,
        device="cpu",
        use_bf16=False,
        group_split_mode="stretch",
        group_stretch_sec=0.5,
    )
    eps_s = load_episodes_from_paths([solo_path, grp_a, grp_b], cfg_stretch)
    train_s, val_s = split_prepared_episodes(
        eps_s, val_fraction=0.25, seed=42, group_split_mode="stretch"
    )
    train_g_units = {ep.split_unit for ep in train_s if ep.is_group}
    val_g_units = {ep.split_unit for ep in val_s if ep.is_group}
    assert len(val_g_units) == 2
    assert len(train_g_units) == 6
    assert train_g_units.isdisjoint(val_g_units)

    # Every held-out group stretch contains BOTH slot 1 and slot 2 together
    for unit in val_g_units:
        slots_in_unit = {ep.key[0] for ep in val_s if ep.split_unit == unit}
        assert slots_in_unit == {1, 2}

    # Both slots are cut at the same decisions, although their own clocks differ by 700 ms
    for unit in train_g_units | val_g_units:
        lengths = {ep.key[0]: ep.length for ep in (*train_s, *val_s) if ep.split_unit == unit}
        assert lengths == {1: 5, 2: 5}

    # Stretch cuts mark earlier slices truncated (never terminated) and reset recurrent state after
    group_eps_s = [ep for ep in eps_s if ep.is_group]
    assert any(ep.truncated and not ep.terminated for ep in group_eps_s)
    assert all(bool(ep.recurrent_reset[0]) for ep in group_eps_s if ep.segment_index > 0)

    # Solo episodes still split cleanly between train and val
    assert len([ep for ep in train_s if not ep.is_group]) == 1
    assert len([ep for ep in val_s if not ep.is_group]) == 1

    # 2. Mode "file" holds out one complete group file (both slots) with zero same-file overlap
    cfg_file = BCTrainConfig(
        burn_in=1,
        train_len=4,
        val_fraction=0.5,
        seed=42,
        device="cpu",
        use_bf16=False,
        group_split_mode="file",
    )
    eps_f = load_episodes_from_paths([solo_path, grp_a, grp_b], cfg_file)
    train_f, val_f = split_prepared_episodes(
        eps_f, val_fraction=0.5, seed=42, group_split_mode="file"
    )
    train_f_units = {ep.split_unit for ep in train_f if ep.is_group}
    val_f_units = {ep.split_unit for ep in val_f if ep.is_group}
    assert len(train_f_units) == 1
    assert len(val_f_units) == 1
    assert train_f_units.isdisjoint(val_f_units)
    assert {ep.key[0] for ep in train_f if ep.is_group} == {1, 2}
    assert {ep.key[0] for ep in val_f if ep.is_group} == {1, 2}


def test_time_stretch_cuts_all_slots_at_the_same_place_of_the_file() -> None:
    """Slots log in one after another, so equal `tick_ms` values are different moments."""
    from eq_agent_trainer.dataset import EpisodeSegment, split_segments_by_time_stretch

    heur = TrajectorySource(kind="Heuristic")
    started = {1: 0, 2: 20_000, 3: 45_000}  # Launch time of each slot
    begin = 60_000  # The common start of the run
    frames: list[TrajectoryFrame] = []
    for t in range(60):
        for slot, launch in started.items():
            if slot == 3 and 20 <= t < 35:
                continue  # Dead, so this slot records nothing for a while
            f = _make_sourced_episode(
                agent_id=slot, session_id=slot, episode_id=1 + (t >= 35), sources=[heur]
            )[0]
            obs = dataclasses.replace(f.obs, tick_ms=begin + t * 100 - launch)
            frames.append(dataclasses.replace(f, tick_id=t, obs=obs))
    by_key: dict[tuple[int, int, int], list[int]] = {}
    for idx, f in enumerate(frames):
        by_key.setdefault((f.agent_id, f.session_id, f.episode_id), []).append(idx)
    segments = [
        EpisodeSegment(
            key=key,
            segment_index=0,
            frames=tuple(frames[i] for i in idxs),
            frame_indices=tuple(idxs),
            truncated=False,
            terminated=True,
            cut_by_exclusion=False,
            started_after_cut=False,
        )
        for key, idxs in by_key.items()
    ]
    cut = split_segments_by_time_stretch(segments, stretch_ms=1000)
    assert sum(len(seg.frames) for seg, _ in cut) == len(frames)
    for seg, bucket in cut:
        assert {f.tick_id // 10 for f in seg.frames} == {bucket}
    assert {b for seg, b in cut if seg.key[0] == 3} == {0, 1, 3, 4, 5}


def test_rare_window_oversampling_cap_and_situation_selection() -> None:
    """Situation-based training weights cap at <= 5x and select only rare combat windows."""
    from eq_agent_trainer.contract import CombatIntent, GoalDirective, TargetAction
    from eq_agent_trainer.train_bc import compute_rare_window_weights

    with pytest.raises(ValueError, match="rare_window_weight"):
        BCTrainConfig(rare_window_weight=5.5)
    with pytest.raises(ValueError, match="rare_window_weight"):
        BCTrainConfig(rare_window_weight=0.5)

    heur = TrajectorySource(kind="Heuristic")
    cfg = BCTrainConfig(
        burn_in=0, train_len=4, device="cpu", use_bf16=False, rare_window_weight=4.0
    )
    raw = _make_sourced_episode(agent_id=1, session_id=701, episode_id=1, sources=[heur] * 12)
    frames: list[TrajectoryFrame] = []
    for t, f in enumerate(raw):
        obs = dataclasses.replace(
            f.obs,
            goal=GoalDirective(kind="HoldCamp", x=0.0, y=0.0, z=0.0, role="MainTank"),
            self_state=dataclasses.replace(f.obs.self_state, auto_attack_on=(t == 5)),
        )
        # Normal ticks have no attack/target change; tick 5 has AttackOff; tick 9 has tank switch
        if t == 5:
            intent = dataclasses.replace(f.intent, combat=CombatIntent(auto_attack=False))
        elif t == 9:
            ent = obs.nearby[0]
            intent = dataclasses.replace(
                f.intent,
                combat=CombatIntent(
                    target=TargetAction(kind="Select", spawn_id=ent.spawn_id, revision=ent.revision)
                ),
            )
        else:
            intent = dataclasses.replace(f.intent, combat=CombatIntent())
        frames.append(dataclasses.replace(f, obs=obs, intent=intent))

    ep = prepare_episode((1, 701, 1), frames, cfg)
    windows = [(0, 0), (0, 4), (0, 8)]
    weights = compute_rare_window_weights([ep], windows, train_len=4, rare_weight=4.0)
    assert weights == [1.0, 4.0, 4.0]
    assert max(weights) <= 5.0
    assert compute_rare_window_weights([ep], windows, train_len=4, rare_weight=1.0) == [
        1.0,
        1.0,
        1.0,
    ]
