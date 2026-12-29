"""Unit and integration tests for Stage 1 BC and Stage 2 DAgger (`train_bc.py`)."""

from __future__ import annotations

import dataclasses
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
    RecordingReport,
    check_recording_velocity_sanity,
    read_eqtraj_checked,
    recording_report_path,
    write_eqtraj,
    write_recording_report,
)
from eq_agent_trainer.featurizer import FeaturizerConfig
from eq_agent_trainer.model import (
    TacticalPolicyNet,
    unpack_policy_checkpoint,
    unpack_policy_checkpoint_metadata,
)
from eq_agent_trainer.train_bc import (
    HEAD_NAMES,
    BCEvalMetrics,
    BCTrainConfig,
    _aggregate_stats,
    build_arg_parser,
    build_window_index,
    collate_windows,
    compute_bc_chunk_loss,
    load_episodes_from_paths,
    prepare_episode,
    source_loss_weight,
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
        match=rf"observation_revision=1 but this trainer understands only {OBSERVATION_REVISION}",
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

    # 7. CLI flag defaults to False and is opt-in only
    cli_default = build_arg_parser().parse_args(["--dataset", "a.eqtraj", "--run-dir", "out"])
    assert cli_default.allow_legacy_recordings is False
    cli_opt_in = build_arg_parser().parse_args(
        ["--dataset", "a.eqtraj", "--run-dir", "out", "--allow-legacy-recordings"]
    )
    assert cli_opt_in.allow_legacy_recordings is True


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
