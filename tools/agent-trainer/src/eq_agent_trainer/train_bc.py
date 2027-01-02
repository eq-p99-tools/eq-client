"""Stage 1 Offline Behavior Cloning and Stage 2 DAgger trainer (`train_bc.py`).

Implements `docs/agent-training-spec.md` Sections 4, 5, 7, and 8:
- Contiguous `burn_in + train_len` windows (`32 + 64 = 96` ticks default) strictly within one
  `episode_id`, running the burn-in prefix under `torch.no_grad()` to warm the GRU hidden state
  and resetting `h` on `recurrent_reset`.
- Zero loss weight on `TrajectorySource::Model(_)` frames (warm-up only — never imitated) and on
  `fallback_tick == true` frames.
- Upweighting for `Human` (`3x`) and `HumanTakeover` (`5x`) demonstrations over `Heuristic` (`1x`).
- Per-head masked-action hygiene: any recorded label falling on a masked-out action (or `-1`)
  zeroes only that head's loss on that frame (preventing `-inf`/`NaN`) and increments
  `masked_human_action_count[head]`.
- Episode-level 90/10 train/val split, rare-event recall logging (`Taunt`, `Assist`, `Sit`, target
  switches), TensorBoard summaries, and `weights_only=True` checkpoints.
"""

from __future__ import annotations

import argparse
import ctypes
import dataclasses
import json
import logging
import math
import random
import sys
from collections import defaultdict
from collections.abc import Sequence
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

import numpy as np
import torch
import torch.nn.functional as F
from torch import Tensor
from torch.utils.tensorboard import SummaryWriter

from eq_agent_trainer.bc_grading import (
    EVENT_TOLERANCE_1S_TICKS,
    BCPrePlayReport,
    compute_dead_or_unconscious_flags,
    compute_post_death_return_flags,
    compute_preplay_grading_report,
    compute_wrong_place_flags,
    count_recording_deaths,
    format_preplay_grading_comparison,
)
from eq_agent_trainer.constants import (
    ABILITY_SLOTS,
    LOCOMOTION_MODES,
    MAX_GROUP_MEMBERS,
    MAX_NEARBY_ACTORS,
)
from eq_agent_trainer.contract import (
    ActorObs,
    AgentObservation,
    GroupMemberObs,
    TrajectoryFrame,
)
from eq_agent_trainer.dataset import (
    EpisodeKey,
    EpisodeSegment,
    SessionKey,
    SplitManifest,
    _recording_clock_ms,
    apply_recording_exclusions,
    check_recording_integrity,
    check_recording_self_velocity_consistency,
    check_recording_stuck_safety,
    check_recording_velocity_sanity,
    drop_last_episode_per_session,
    file_sha256,
    partition_segments_by_split_stretches,
    read_eqtraj_checked,
    read_eqtraj_header,
    read_recording_exclusions,
    read_recording_report,
    read_split_manifest,
    recording_exclude_path,
    recording_has_group,
    resolve_split_manifest_recordings,
    split_episodes_by_id,
    split_segments_by_time_stretch,
    validate_episode_continuity,
    validate_frame_privacy,
    validate_recording_observation_revision,
    validate_training_header,
)
from eq_agent_trainer.featurizer import (
    ABILITY_DIM,
    AUTO_ATTACK_DIM,
    DEFAULT_FEATURIZER_CONFIG,
    ENTITY_DIM,
    GROUP_DIM,
    LOCOMOTION_MODE_DIM,
    MELEE_STRIKE_ABILITIES,
    POSTURE_DIM,
    SELF_DIM,
    STEER_DIM,
    TARGET_PTR_ASSIST_OFFSET,
    TARGET_PTR_CLEAR,
    TARGET_PTR_DIM,
    TARGET_PTR_ENTITY_OFFSET,
    ActionMasks,
    EventRingAccumulator,
    FeaturizedObservation,
    FeaturizerConfig,
    compute_action_masks,
    encode_frame_to_labels,
    featurize_observation,
    should_reset_combat_memory,
    target_ptr_changes_target,
)
from eq_agent_trainer.model import (
    ModelConfig,
    PolicyOutputs,
    TacticalPolicyNet,
    masked_logits,
    save_policy_weights,
    unpack_policy_checkpoint_metadata,
    validate_policy_state_dict,
)
from eq_agent_trainer.targeting import (
    ROLE_CODE_MAIN_TANK,
    TankFocus,
    TargetGameplayReport,
    assist_goal_group_slot,
    build_rule_target_predictions,
    build_tank_focus_snapshots,
    build_tank_target_timeline,
    build_target_training_supervision,
    compute_gameplay_target_metrics,
    compute_target_tie_set,
    helper_sees_fight,
    is_in_fight,
    lookup_tank_target_spawn_id,
    predict_rule_target_ptr,
    resolve_tank_entity_slot,
    role_to_code,
    tank_choice_from_obs,
    validate_target_tie_rule_version,
)

LOGGER = logging.getLogger(__name__)
HEAD_NAMES: tuple[str, ...] = ("locomotion_mode", "target_ptr", "auto_attack", "ability", "posture")
TAUNT_ABILITY_LABEL: int = 1 + ABILITY_SLOTS.index("Taunt")
DEFAULT_EVENT_TOLERANCE_TICKS: int = 5
GROUP_SPLIT_MODES: tuple[str, ...] = ("episode", "stretch", "file")


@dataclass(frozen=True, slots=True)
class BCTrainConfig:
    """Hyperparameters for Stage 1 BC and Stage 2 DAgger fine-tuning."""

    burn_in: int = 32
    train_len: int = 64
    window_stride: int = 32
    batch_size: int = 32
    epochs: int = 10
    lr: float = 3e-4
    weight_decay: float = 1e-4
    grad_clip_norm: float = 1.0
    val_fraction: float = 0.1
    seed: int = 42
    device: str = "cuda"
    use_bf16: bool = True

    # Source weights (Model is ALWAYS 0.0 and never configurable to > 0)
    heuristic_weight: float = 1.0
    human_weight: float = 3.0
    human_takeover_weight: float = 5.0

    # Per-head loss weights & rare-event non-NoOp weighting
    w_mode: float = 1.0
    w_steer: float = 2.0
    w_ptr: float = 1.5
    w_atk: float = 1.5
    w_ab: float = 1.5
    w_pos: float = 1.0
    non_noop_weight: float = 4.0
    huber_delta: float = 0.25

    policy_version: int | None = None
    enable_tensorboard: bool = True
    # Test/recovery escape hatch only; never allow files without the trainer's revision by default.
    allow_legacy_recordings: bool = False
    # Disable LocomotionMode::Steer (and continuous steer head) for heuristic-only Stage 1 runs.
    allow_steer: bool = True
    # How group recordings are split between train and val:
    # - "episode": independent per-(agent_id, session_id, episode_id) split (legacy default).
    # - "stretch": synchronized `group_stretch_sec` time stretches across all group members.
    # - "file": hold out whole group recording files together.
    group_split_mode: str = "episode"
    group_stretch_sec: float = 120.0
    # Optional path to a fixed JSON split manifest (`select` + `test` stretches).
    split_file: str | None = None
    # When True, also save `model_epoch_NNN.pt` after each epoch alongside `model_best.pt`.
    keep_epochs: bool = False
    # Use multi-positive set loss over the narrowed best-rank tie set (tank -> in_melee_range ->
    # min_hp+5 -> min_dist+2) and suppress target loss on switches away from a kept target.
    use_tie_set_loss: bool = True
    # Situation-based training window oversampling multiplier (strictly in [1.0, 5.0]); never
    # applied to validation or grading.
    rare_window_weight: float = 1.0

    def __post_init__(self) -> None:
        if self.group_split_mode not in GROUP_SPLIT_MODES:
            raise ValueError(
                f"group_split_mode must be one of {GROUP_SPLIT_MODES}, "
                f"got {self.group_split_mode!r}"
            )
        if not math.isfinite(self.group_stretch_sec) or self.group_stretch_sec <= 0.0:
            raise ValueError(
                f"group_stretch_sec must be finite and > 0, got {self.group_stretch_sec!r}"
            )
        if not math.isfinite(self.rare_window_weight) or not (
            1.0 <= self.rare_window_weight <= 5.0
        ):
            raise ValueError(
                f"rare_window_weight must be in [1.0, 5.0], got {self.rare_window_weight!r}"
            )

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(slots=True)
class PreparedEpisode:
    """Pre-featurized tensors and labels for a single complete episode."""

    key: EpisodeKey
    length: int
    self_vec: np.ndarray  # float32[L, SELF_DIM]
    entities: np.ndarray  # float32[L, 24, ENTITY_DIM]
    entity_mask: np.ndarray  # bool[L, 24]
    group: np.ndarray  # float32[L, 6, GROUP_DIM]
    group_mask: np.ndarray  # bool[L, 6]
    recurrent_reset: np.ndarray  # bool[L]

    # Action labels
    locomotion_mode: np.ndarray  # int64[L]
    steer: np.ndarray  # float32[L, 3]
    target_ptr: np.ndarray  # int64[L]
    auto_attack: np.ndarray  # int64[L]
    ability: np.ndarray  # int64[L]
    posture: np.ndarray  # int64[L]

    # Hard masks (with target-mutation barrier applied to auto_attack & ability)
    locomotion_mask: np.ndarray  # bool[L, 4]
    steer_active: np.ndarray  # bool[L]
    target_ptr_mask: np.ndarray  # bool[L, 32]
    auto_attack_mask: np.ndarray  # bool[L, 3]
    ability_mask: np.ndarray  # bool[L, 13]
    posture_mask: np.ndarray  # bool[L, 3]

    # Sample weighting & provenance
    sample_weight: np.ndarray  # float32[L] (0.0 for Model and fallback_tick frames)
    is_human: np.ndarray  # bool[L] (Human or HumanTakeover)
    segment_index: int = 0
    truncated: bool = False
    terminated: bool = False
    cut_by_exclusion: bool = False
    cut_by_gap: bool = False
    # Per-tick target_ptr identity `(kind, spawn_id, revision)` for tolerant creature matching:
    # kind 0=NoOp, 1=Clear, 2=Assist(member), 3=Entity(actor)
    target_ptr_identity: np.ndarray | None = None  # int64[L, 32, 3]
    # True on ticks where >= 2 permitted living NPC opponents exist in `ordered_entities`.
    multi_target_choice: np.ndarray | None = None  # bool[L]
    # Strictly causal simple-baseline discrete predictions for each tick of this episode.
    baseline_preds: EpisodeActionPredictions | None = None
    # Pre-barrier combat masks (`target_changed=False`) and per-pointer barrier flags so
    # evaluation decodes model combat actions under the model's own chosen target barrier.
    pre_auto_attack_mask: np.ndarray | None = None  # bool[L, 3]
    pre_ability_mask: np.ndarray | None = None  # bool[L, 13]
    ptr_triggers_barrier: np.ndarray | None = None  # bool[L, 32]
    is_group: bool = False
    split_unit: tuple[Any, ...] | None = None
    observation_revision: int | None = None
    target_tie_rule_version: int | None = None
    # Tie-set target supervision and gameplay-graded targeting evaluation metadata.
    target_positive_mask: np.ndarray | None = None  # bool[L, 32]
    target_loss_suppressed: np.ndarray | None = None  # bool[L]
    target_equal_flip: np.ndarray | None = None  # bool[L]
    target_legacy_kept_switch: np.ndarray | None = None  # bool[L]
    target_outside_tie_set: np.ndarray | None = None  # bool[L]
    target_outside_entity_list: np.ndarray | None = None  # bool[L]
    target_post_gap_focus_uncertain: np.ndarray | None = None  # bool[L]
    target_present_keeps: np.ndarray | None = None  # bool[L]
    target_in_fight: np.ndarray | None = None  # bool[L]
    target_tick_dt_ms: np.ndarray | None = None  # int64[L]
    target_helper_sees_fight: np.ndarray | None = None  # bool[L]
    target_stay_best_outside_tie: np.ndarray | None = None  # bool[L]
    target_stay_worse_rank: np.ndarray | None = None  # bool[L]
    target_entity_rank: np.ndarray | None = None  # int8[L, 24] (-1 if ineligible)
    target_best_rank: np.ndarray | None = None  # int8[L] (-1 if none eligible)
    target_tie_size: np.ndarray | None = None  # int16[L]
    target_rule_anchor_slot: np.ndarray | None = None  # int8[L] (-1 if none)
    target_rule_ptr: np.ndarray | None = None  # int64[L]
    target_rule_tie_mask: np.ndarray | None = None  # bool[L, 32]
    target_role_code: np.ndarray | None = None  # int8[L]
    target_current_entity_slot: np.ndarray | None = None  # int8[L] (-1 if none)
    target_tank_entity_slot: np.ndarray | None = None  # int8[L] (-1 if unknown)
    target_tank_assist_slot: np.ndarray | None = None  # int8[L] (-1 if none)
    # True on post-death walk-back/regroup ticks (`SelfDied`/`SelfRespawned` until back at camp).
    post_death_return: np.ndarray | None = None  # bool[L]
    # True where the observation itself shows the character dead or unconscious.
    dead_or_unconscious: np.ndarray | None = None  # bool[L]
    # True where this viewer saw another group member far from their actual recorded position.
    wrong_place: np.ndarray | None = None  # bool[L]
    # Short run label (e.g. "T1108") and total SelfDied events in the source recording.
    recording_name: str | None = None
    recording_deaths: int = 0


@dataclass(slots=True)
class BCChunkBatch:
    """Collated `[B, burn_in + train_len, ...]` chunk batch strictly within episode boundaries."""

    self_vec: Tensor
    entities: Tensor
    entity_mask: Tensor
    group: Tensor
    group_mask: Tensor
    recurrent_reset: Tensor
    locomotion_mode: Tensor
    steer: Tensor
    target_ptr: Tensor
    auto_attack: Tensor
    ability: Tensor
    posture: Tensor
    locomotion_mask: Tensor
    steer_active: Tensor
    target_ptr_mask: Tensor
    auto_attack_mask: Tensor
    ability_mask: Tensor
    posture_mask: Tensor
    sample_weight: Tensor
    is_human: Tensor
    valid_step: Tensor  # bool[B, W] (False on right-padded slots for short episodes)
    multi_target_choice: Tensor  # bool[B, W] (>= 2 permitted living NPC opponents)
    pre_auto_attack_mask: Tensor  # bool[B, W, 3] (target_changed=False)
    pre_ability_mask: Tensor  # bool[B, W, 13] (target_changed=False)
    ptr_triggers_barrier: Tensor  # bool[B, W, 32] (True if ptr index mutates target)
    target_positive_mask: Tensor | None = None  # bool[B, W, 32]
    target_loss_suppressed: Tensor | None = None  # bool[B, W]
    # True on ticks left out of learning loss (post_death_return | dead_or_unconscious |
    # wrong_place) while still stepping GRU state forward without resetting memory.
    exclude_from_loss: Tensor | None = None  # bool[B, W]


@dataclass(frozen=True, slots=True)
class ActionClassMetrics:
    """Per-action support, prediction count, recall, precision, and false-positive rate."""

    support: int = 0
    predicted: int = 0
    true_positives: int = 0
    false_positives: int = 0
    recall: float | None = None
    precision: float | None = None
    fp_rate: float = 0.0

    def to_dict(self) -> dict[str, int | float | None]:
        return asdict(self)


@dataclass(slots=True)
class BCEvalMetrics:
    """Loss, per-head accuracy, steer MSE, masked-human counters, rare recall, and per-action PR."""

    loss: float = 0.0
    supervised_steps: int = 0
    head_accuracy: dict[str, float] = field(default_factory=dict)
    steer_mse: float = 0.0
    masked_human_action_count: dict[str, int] = field(
        default_factory=lambda: {h: 0 for h in HEAD_NAMES}
    )
    masked_total_action_count: dict[str, int] = field(
        default_factory=lambda: {h: 0 for h in HEAD_NAMES}
    )
    rare_recall: dict[str, float] = field(default_factory=dict)
    action_metrics: dict[str, ActionClassMetrics] = field(default_factory=dict)
    action_metrics_tol5: dict[str, ActionClassMetrics] = field(default_factory=dict)
    action_metrics_tol10: dict[str, ActionClassMetrics] = field(default_factory=dict)
    baseline_action_metrics: dict[str, ActionClassMetrics] = field(default_factory=dict)
    baseline_action_metrics_tol5: dict[str, ActionClassMetrics] = field(default_factory=dict)
    baseline_action_metrics_tol10: dict[str, ActionClassMetrics] = field(default_factory=dict)
    gameplay_target_metrics: TargetGameplayReport | None = None
    baseline_gameplay_target_metrics: TargetGameplayReport | None = None
    preplay_grading: BCPrePlayReport | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "loss": self.loss,
            "supervised_steps": self.supervised_steps,
            "head_accuracy": dict(self.head_accuracy),
            "steer_mse": self.steer_mse,
            "masked_human_action_count": dict(self.masked_human_action_count),
            "masked_total_action_count": dict(self.masked_total_action_count),
            "rare_recall": dict(self.rare_recall),
            "action_metrics": {k: v.to_dict() for k, v in self.action_metrics.items()},
            "action_metrics_tol5": {k: v.to_dict() for k, v in self.action_metrics_tol5.items()},
            "action_metrics_tol10": {k: v.to_dict() for k, v in self.action_metrics_tol10.items()},
            "baseline_action_metrics": {
                k: v.to_dict() for k, v in self.baseline_action_metrics.items()
            },
            "baseline_action_metrics_tol5": {
                k: v.to_dict() for k, v in self.baseline_action_metrics_tol5.items()
            },
            "baseline_action_metrics_tol10": {
                k: v.to_dict() for k, v in self.baseline_action_metrics_tol10.items()
            },
            "gameplay_target_metrics": (
                None
                if self.gameplay_target_metrics is None
                else self.gameplay_target_metrics.to_dict()
            ),
            "baseline_gameplay_target_metrics": (
                None
                if self.baseline_gameplay_target_metrics is None
                else self.baseline_gameplay_target_metrics.to_dict()
            ),
            "preplay_grading": (
                None if self.preplay_grading is None else self.preplay_grading.to_dict()
            ),
        }


def is_permitted_opponent(actor: ActorObs) -> bool:
    """Return True if `actor` is a living, attackable, goal-authorized NPC opponent."""
    return (
        actor.kind == "Npc"
        and actor.attackable
        and actor.goal_authorized
        and actor.posture != "Dead"
    )


@dataclass(frozen=True, slots=True)
class BaselineTickPrediction:
    """Single-tick strictly causal simple-baseline predictions across all 5 discrete heads."""

    locomotion_mode: int
    target_ptr: int
    auto_attack: int
    ability: int
    posture: int


def predict_simple_baseline_tick(
    obs: AgentObservation,
    ordered_entities: Sequence[ActorObs],
    ordered_group: Sequence[GroupMemberObs],
    pre_barrier_masks: ActionMasks,
    *,
    allow_steer: bool = True,
    target_tie_rule_version: int | None = None,
    tank_focus: TankFocus | None = None,
) -> BaselineTickPrediction:
    """Compute a strictly causal simple-rule baseline guess from `obs` and pre-barrier masks.

    Never reads recorded intents or future ticks, and applies the same target-mutation barrier
    as live serving:
    - Target: keep a living permitted target (except versions 2 and 3 MainTank rejoin to a helper's
      weaker same-rank opponent); otherwise assist on `AssistMember`, select the goal target
      on `EngageTarget`, or pick the nearest permitted living NPC (attacking me first).
    - Auto-attack: turn on when a living permitted target is selected and unmasked; turn off when
      unmasked without a valid permitted target or during `Rest`.
    - Ability: `Taunt` if unmasked, role is `MainTank`, and current target is hitting a
      groupmate and not me; else the first unmasked melee strike in canonical `ABILITY_SLOTS`
      order.
    - Posture: `Sit` during `Rest` below `target_hp_pct`; `Stand` otherwise when unmasked.
    - Locomotion: `StickTarget` on a living permitted target, `NavigateToGoal` on travel/follow
      or outside `HoldCamp.radius`, else `Idle`.
    """
    entities_tuple = tuple(ordered_entities)
    group_tuple = tuple(ordered_group)
    has_valid_target = obs.target is not None and is_permitted_opponent(obs.target)

    # Head 2: Target Pointer (evaluated first for the target-mutation barrier).
    # Uses `compute_target_tie_set` (matching `heuristic.rs` priority ranks and narrowing),
    # keeping the `AssistMember` assist fallback when no target is selected, no runner is present,
    # and the helper cannot yet observe the tank's creature.
    tie_set = compute_target_tie_set(
        obs,
        entities_tuple,
        target_tie_rule_version=target_tie_rule_version,
        tank_focus=tank_focus,
    )
    ptr = predict_rule_target_ptr(tie_set, pre_barrier_masks.target_ptr)
    if (
        not has_valid_target
        and obs.goal.kind == "AssistMember"
        and obs.goal.member_spawn_id is not None
        and obs.goal.member_revision is not None
        and tie_set.best_rank != 0
        and tank_choice_from_obs(obs, entities_tuple) is None
    ):
        for i, member in enumerate(group_tuple):
            slot = TARGET_PTR_ASSIST_OFFSET + i
            if (
                member.spawn_id == obs.goal.member_spawn_id
                and member.revision == obs.goal.member_revision
                and pre_barrier_masks.target_ptr[slot]
            ):
                ptr = slot
                break

    target_changed = target_ptr_changes_target(obs, ptr, entities_tuple)
    post_masks = (
        compute_action_masks(
            obs,
            entities_tuple,
            group_tuple,
            target_changed=True,
            allow_steer=allow_steer,
        )
        if target_changed
        else pre_barrier_masks
    )

    # Head 3: Auto-Attack
    if post_masks.auto_attack[1] and has_valid_target:
        atk = 1
    elif post_masks.auto_attack[2] and ((not has_valid_target) or obs.goal.kind == "Rest"):
        atk = 2
    else:
        atk = 0

    # Head 4: Melee Ability
    ab = 0
    if (
        post_masks.ability[TAUNT_ABILITY_LABEL]
        and obs.goal.role == "MainTank"
        and obs.target is not None
        and obs.target.hitting_group_member is not None
        and not obs.target.is_hitting_me
    ):
        ab = TAUNT_ABILITY_LABEL
    else:
        for k, name in enumerate(ABILITY_SLOTS):
            if name in MELEE_STRIKE_ABILITIES and post_masks.ability[1 + k]:
                ab = 1 + k
                break

    # Head 5: Posture
    rest_needs_sit = obs.goal.kind == "Rest" and obs.self_state.hp_pct < obs.goal.target_hp_pct
    if rest_needs_sit and post_masks.posture[2]:
        pos = 2
    elif (not rest_needs_sit) and post_masks.posture[1]:
        pos = 1
    else:
        pos = 0

    # Head 1a: Locomotion Mode
    if post_masks.locomotion_mode[2] and has_valid_target:
        mode = 2
    elif post_masks.locomotion_mode[3] and obs.goal.kind in ("MoveTo", "FollowMember"):
        mode = 3
    elif post_masks.locomotion_mode[3] and obs.goal.kind == "HoldCamp":
        sx, sy, sz = obs.self_state.pos
        dist_to_camp = math.sqrt(
            (obs.goal.x - sx) ** 2 + (obs.goal.y - sy) ** 2 + (obs.goal.z - sz) ** 2
        )
        mode = 3 if dist_to_camp > obs.goal.radius else 0
    else:
        mode = 0

    return BaselineTickPrediction(
        locomotion_mode=mode,
        target_ptr=ptr,
        auto_attack=atk,
        ability=ab,
        posture=pos,
    )


def source_loss_weight(
    frame: TrajectoryFrame,
    cfg: BCTrainConfig,
    *,
    allow_human: bool = True,
) -> float:
    """Return BC/DAgger loss weight (`0.0` for `Model`, fallback, `SelfDied`, and paused `Human`).

    Pass `allow_human=False` for `Headless` recordings and for sessions that also
    contain `Heuristic` or `Model` frames (where `Human` frames come from pre-arm
    `Owner::Paused` ticks). Recording-only `Graphical` sessions keep `allow_human=True`.
    """
    if frame.fallback_tick:
        return 0.0
    if any(ev.kind == "SelfDied" for ev in frame.obs.events):
        return 0.0
    kind = frame.source.kind
    if kind == "Model":
        return 0.0  # Never imitate Model frames — warm-up only!
    if kind == "HumanTakeover":
        return float(cfg.human_takeover_weight)
    if kind == "Human":
        return float(cfg.human_weight) if allow_human else 0.0
    if kind == "Heuristic":
        return float(cfg.heuristic_weight)
    return 0.0


def prepare_episode(
    key: EpisodeKey,
    frames: Sequence[TrajectoryFrame],
    cfg: BCTrainConfig,
    *,
    featurizer_config: FeaturizerConfig = DEFAULT_FEATURIZER_CONFIG,
    allow_human: bool = True,
    segment_index: int = 0,
    truncated: bool = False,
    terminated: bool = False,
    cut_by_exclusion: bool = False,
    cut_by_gap: bool = False,
    started_after_cut: bool = False,
    is_group: bool = False,
    split_unit: tuple[Any, ...] | None = None,
    observation_revision: int | None = None,
    tank_target_spawn_ids: Sequence[int | None] | None = None,
    target_tie_rule_version: int | None = None,
    tank_focus_states: Sequence[TankFocus] | None = None,
    post_death_return_flags: Sequence[bool] | None = None,
    dead_or_unconscious_flags: Sequence[bool] | None = None,
    wrong_place_flags: Sequence[bool] | None = None,
    recording_name: str | None = None,
    recording_deaths: int | None = None,
    precomputed_feats: Sequence[FeaturizedObservation] | None = None,
) -> PreparedEpisode:
    """Featurize an episode sequentially with causal `EventRingAccumulator` and action masks."""
    n = len(frames)
    if n == 0:
        raise ValueError(f"Episode {key} has zero frames")
    if precomputed_feats is not None and len(precomputed_feats) != n:
        raise ValueError(
            f"precomputed_feats length ({len(precomputed_feats)}) must match frames ({n})"
        )
    resolved_tie_rule_version = validate_target_tie_rule_version(target_tie_rule_version)
    if tank_target_spawn_ids is not None and len(tank_target_spawn_ids) != n:
        raise ValueError(
            f"tank_target_spawn_ids length ({len(tank_target_spawn_ids)}) must match frames ({n})"
        )
    if tank_focus_states is not None and len(tank_focus_states) != n:
        raise ValueError(
            f"tank_focus_states length ({len(tank_focus_states)}) must match frames ({n})"
        )
    if post_death_return_flags is not None and len(post_death_return_flags) != n:
        raise ValueError(
            f"post_death_return_flags length ({len(post_death_return_flags)}) "
            f"must match frames ({n})"
        )
    if dead_or_unconscious_flags is not None and len(dead_or_unconscious_flags) != n:
        raise ValueError(
            f"dead_or_unconscious_flags length ({len(dead_or_unconscious_flags)}) "
            f"must match frames ({n})"
        )
    if wrong_place_flags is not None and len(wrong_place_flags) != n:
        raise ValueError(
            f"wrong_place_flags length ({len(wrong_place_flags)}) must match frames ({n})"
        )
    resolved_post_death_return = np.asarray(
        (
            post_death_return_flags
            if post_death_return_flags is not None
            else compute_post_death_return_flags(frames)
        ),
        dtype=np.bool_,
    )
    resolved_dead_or_unconscious = np.asarray(
        (
            dead_or_unconscious_flags
            if dead_or_unconscious_flags is not None
            else compute_dead_or_unconscious_flags(frames)
        ),
        dtype=np.bool_,
    )
    resolved_wrong_place = (
        np.asarray(wrong_place_flags, dtype=np.bool_)
        if wrong_place_flags is not None
        else np.zeros(n, dtype=np.bool_)
    )
    resolved_recording_deaths = (
        count_recording_deaths(frames) if recording_deaths is None else int(recording_deaths)
    )
    resolved_focus_states: Sequence[TankFocus] | None = None
    if resolved_tie_rule_version >= 2:
        resolved_focus_states = (
            tank_focus_states
            if tank_focus_states is not None
            else build_tank_focus_snapshots(frames)
        )
    validate_episode_continuity(key, frames)
    for frame in frames:
        validate_frame_privacy(frame)

    self_vec = np.zeros((n, SELF_DIM), dtype=np.float32)
    entities = np.zeros((n, MAX_NEARBY_ACTORS, ENTITY_DIM), dtype=np.float32)
    entity_mask = np.zeros((n, MAX_NEARBY_ACTORS), dtype=np.bool_)
    group = np.zeros((n, MAX_GROUP_MEMBERS, GROUP_DIM), dtype=np.float32)
    group_mask = np.zeros((n, MAX_GROUP_MEMBERS), dtype=np.bool_)
    recurrent_reset = np.zeros(n, dtype=np.bool_)

    locomotion_mode = np.zeros(n, dtype=np.int64)
    steer = np.zeros((n, STEER_DIM), dtype=np.float32)
    target_ptr = np.zeros(n, dtype=np.int64)
    auto_attack = np.zeros(n, dtype=np.int64)
    ability = np.zeros(n, dtype=np.int64)
    posture = np.zeros(n, dtype=np.int64)

    locomotion_mask = np.zeros((n, LOCOMOTION_MODE_DIM), dtype=np.bool_)
    steer_active = np.zeros(n, dtype=np.bool_)
    target_ptr_mask = np.zeros((n, TARGET_PTR_DIM), dtype=np.bool_)
    auto_attack_mask = np.zeros((n, AUTO_ATTACK_DIM), dtype=np.bool_)
    ability_mask = np.zeros((n, ABILITY_DIM), dtype=np.bool_)
    posture_mask = np.zeros((n, POSTURE_DIM), dtype=np.bool_)

    sample_weight = np.zeros(n, dtype=np.float32)
    is_human = np.zeros(n, dtype=np.bool_)
    target_ptr_identity = np.zeros((n, TARGET_PTR_DIM, 3), dtype=np.int64)
    multi_target_choice = np.zeros(n, dtype=np.bool_)
    baseline_preds = EpisodeActionPredictions.empty(n)
    pre_auto_attack_mask = np.zeros((n, AUTO_ATTACK_DIM), dtype=np.bool_)
    pre_ability_mask = np.zeros((n, ABILITY_DIM), dtype=np.bool_)
    ptr_triggers_barrier = np.zeros((n, TARGET_PTR_DIM), dtype=np.bool_)

    target_positive_mask = np.zeros((n, TARGET_PTR_DIM), dtype=np.bool_)
    target_loss_suppressed = np.zeros(n, dtype=np.bool_)
    target_equal_flip = np.zeros(n, dtype=np.bool_)
    target_legacy_kept_switch = np.zeros(n, dtype=np.bool_)
    target_outside_tie_set = np.zeros(n, dtype=np.bool_)
    target_outside_entity_list = np.zeros(n, dtype=np.bool_)
    target_post_gap_focus_uncertain = np.zeros(n, dtype=np.bool_)
    target_present_keeps = np.zeros(n, dtype=np.bool_)
    target_in_fight = np.zeros(n, dtype=np.bool_)
    target_tick_dt_ms = np.zeros(n, dtype=np.int64)
    target_helper_sees_fight = np.zeros(n, dtype=np.bool_)
    target_stay_best_outside_tie = np.zeros(n, dtype=np.bool_)
    target_stay_worse_rank = np.zeros(n, dtype=np.bool_)
    target_entity_rank = np.full((n, MAX_NEARBY_ACTORS), -1, dtype=np.int8)
    target_best_rank = np.full(n, -1, dtype=np.int8)
    target_tie_size = np.zeros(n, dtype=np.int16)
    target_rule_anchor_slot = np.full(n, -1, dtype=np.int8)
    target_rule_ptr = np.zeros(n, dtype=np.int64)
    target_rule_tie_mask = np.zeros((n, TARGET_PTR_DIM), dtype=np.bool_)
    target_role_code = np.zeros(n, dtype=np.int8)
    target_current_entity_slot = np.full(n, -1, dtype=np.int8)
    target_tank_entity_slot = np.full(n, -1, dtype=np.int8)
    target_tank_assist_slot = np.full(n, -1, dtype=np.int8)

    ring = EventRingAccumulator(config=featurizer_config)
    prev_obs = None
    prev_epoch: int | None = None
    for t, frame in enumerate(frames):
        if precomputed_feats is not None:
            feat = precomputed_feats[t]
        else:
            epoch_rose = prev_epoch is not None and frame.control_epoch > prev_epoch
            reset_memory = should_reset_combat_memory(
                prev_obs,
                frame.obs,
                same_session=True,
                episode_reset=frame.episode_reset,
                recurrent_reset=bool(frame.recurrent_reset or epoch_rose),
                follows_gap=bool(t == 0 and started_after_cut),
            )
            feat = featurize_observation(
                frame.obs,
                event_ring=ring,
                reset_event_ring=reset_memory,
                config=featurizer_config,
            )
            prev_obs = frame.obs
            prev_epoch = frame.control_epoch
        labels = encode_frame_to_labels(frame, feat.ordered_entities, feat.ordered_group)
        # Recompute combat masks with the recorded target-mutation barrier state.
        masks = (
            compute_action_masks(
                frame.obs,
                feat.ordered_entities,
                feat.ordered_group,
                target_changed=True,
                allow_steer=featurizer_config.allow_steer,
            )
            if labels.target_changed
            else feat.masks
        )

        self_vec[t] = feat.self_vec
        entities[t] = feat.entities
        entity_mask[t] = feat.entity_mask
        group[t] = feat.group
        group_mask[t] = feat.group_mask
        recurrent_reset[t] = bool(
            (t == 0 and started_after_cut) or frame.recurrent_reset or frame.episode_reset
        )

        target_ptr_identity[t, TARGET_PTR_CLEAR, 0] = 1
        for i, member in enumerate(feat.ordered_group):
            if member.spawn_id is not None and member.revision is not None:
                target_ptr_identity[t, TARGET_PTR_ASSIST_OFFSET + i] = (
                    2,
                    int(member.spawn_id),
                    int(member.revision),
                )
        for j, actor in enumerate(feat.ordered_entities):
            target_ptr_identity[t, TARGET_PTR_ENTITY_OFFSET + j] = (
                3,
                int(actor.spawn_id),
                int(actor.revision),
            )
        multi_target_choice[t] = (
            sum(1 for actor in feat.ordered_entities if is_permitted_opponent(actor)) >= 2
        )
        frame_focus = None if resolved_focus_states is None else resolved_focus_states[t]
        base_pred = predict_simple_baseline_tick(
            frame.obs,
            feat.ordered_entities,
            feat.ordered_group,
            feat.masks,
            allow_steer=featurizer_config.allow_steer,
            target_tie_rule_version=resolved_tie_rule_version,
            tank_focus=frame_focus,
        )
        baseline_preds.filled[t] = True
        baseline_preds.mode_pred[t] = base_pred.locomotion_mode
        baseline_preds.ptr_pred[t] = base_pred.target_ptr
        baseline_preds.atk_pred[t] = base_pred.auto_attack
        baseline_preds.ab_pred[t] = base_pred.ability
        baseline_preds.pos_pred[t] = base_pred.posture

        locomotion_mode[t] = labels.locomotion_mode
        steer[t] = labels.steer
        target_ptr[t] = labels.target_ptr
        auto_attack[t] = labels.auto_attack
        ability[t] = labels.ability
        posture[t] = labels.posture

        locomotion_mask[t] = masks.locomotion_mode
        steer_active[t] = masks.steer_active
        target_ptr_mask[t] = masks.target_ptr
        auto_attack_mask[t] = masks.auto_attack
        ability_mask[t] = masks.ability
        posture_mask[t] = masks.posture
        pre_auto_attack_mask[t] = feat.masks.auto_attack
        pre_ability_mask[t] = feat.masks.ability
        for ptr_idx in range(1, TARGET_PTR_DIM):
            ptr_triggers_barrier[t, ptr_idx] = target_ptr_changes_target(
                frame.obs, ptr_idx, feat.ordered_entities
            )

        sample_weight[t] = source_loss_weight(frame, cfg, allow_human=allow_human)
        is_human[t] = frame.source.kind == "HumanTakeover" or (
            allow_human and frame.source.kind == "Human"
        )

        # Supervision uses only the helper's own observation (`tank_choice_from_obs`), matching
        # `heuristic.rs::opponent` with zero cross-client peeking.
        sup = build_target_training_supervision(
            frame.obs,
            feat.ordered_entities,
            labels.target_ptr,
            target_tie_rule_version=resolved_tie_rule_version,
            tank_focus=frame_focus,
        )
        target_positive_mask[t] = sup.positive_mask
        target_loss_suppressed[t] = sup.suppress_target_loss
        target_equal_flip[t] = sup.flipped_between_equals
        target_legacy_kept_switch[t] = sup.legacy_switch_from_kept
        target_outside_tie_set[t] = sup.outside_tie_set
        target_outside_entity_list[t] = sup.outside_entity_list
        target_post_gap_focus_uncertain[t] = sup.post_gap_focus_uncertain
        target_present_keeps[t] = sup.tie_set.present_target_keeps
        target_in_fight[t] = is_in_fight(frame.obs, feat.ordered_entities)
        target_helper_sees_fight[t] = helper_sees_fight(frame.obs, feat.ordered_entities)
        target_stay_best_outside_tie[t] = sup.stay_best_rank_outside_tie
        target_stay_worse_rank[t] = sup.stay_worse_rank
        for slot_idx, rank_val in sup.tie_set.eligible_ranks.items():
            target_entity_rank[t, slot_idx] = rank_val
        if sup.tie_set.best_rank is not None:
            target_best_rank[t] = sup.tie_set.best_rank
        target_tie_size[t] = len(sup.tie_set.tie_slots)
        if sup.tie_set.anchor_slot is not None:
            target_rule_anchor_slot[t] = sup.tie_set.anchor_slot
        assist_slot_t = assist_goal_group_slot(frame.obs, feat.ordered_group)
        target_tank_assist_slot[t] = assist_slot_t
        target_rule_ptr[t] = predict_rule_target_ptr(
            sup.tie_set, feat.masks.target_ptr, assist_slot=assist_slot_t
        )
        for slot_idx in sup.tie_set.tie_slots:
            target_rule_tie_mask[t, TARGET_PTR_ENTITY_OFFSET + slot_idx] = True
        target_role_code[t] = role_to_code(sup.tie_set.role)
        if sup.tie_set.current_target_slot is not None:
            target_current_entity_slot[t] = sup.tie_set.current_target_slot
        if tank_target_spawn_ids is not None:
            target_tank_entity_slot[t] = resolve_tank_entity_slot(
                feat.ordered_entities, tank_target_spawn_ids[t]
            )

    # Compute per-tick elapsed duration from recorded `tick_ms` differences (never crossing resets).
    run_starts = [0]
    for t in range(1, n):
        if bool(recurrent_reset[t]):
            run_starts.append(t)
    run_starts.append(n)
    for r_start, r_end in zip(run_starts, run_starts[1:], strict=False):
        if r_end - r_start <= 1:
            continue
        first_dt = max(0, int(frames[r_start + 1].obs.tick_ms) - int(frames[r_start].obs.tick_ms))
        target_tick_dt_ms[r_start] = first_dt
        for t in range(r_start + 1, r_end):
            target_tick_dt_ms[t] = max(
                0, int(frames[t].obs.tick_ms) - int(frames[t - 1].obs.tick_ms)
            )

    return PreparedEpisode(
        key=key,
        length=n,
        self_vec=self_vec,
        entities=entities,
        entity_mask=entity_mask,
        group=group,
        group_mask=group_mask,
        recurrent_reset=recurrent_reset,
        locomotion_mode=locomotion_mode,
        steer=steer,
        target_ptr=target_ptr,
        auto_attack=auto_attack,
        ability=ability,
        posture=posture,
        locomotion_mask=locomotion_mask,
        steer_active=steer_active,
        target_ptr_mask=target_ptr_mask,
        auto_attack_mask=auto_attack_mask,
        ability_mask=ability_mask,
        posture_mask=posture_mask,
        sample_weight=sample_weight,
        is_human=is_human,
        segment_index=segment_index,
        truncated=truncated,
        terminated=terminated,
        cut_by_exclusion=cut_by_exclusion,
        cut_by_gap=cut_by_gap,
        target_ptr_identity=target_ptr_identity,
        multi_target_choice=multi_target_choice,
        baseline_preds=baseline_preds,
        pre_auto_attack_mask=pre_auto_attack_mask,
        pre_ability_mask=pre_ability_mask,
        ptr_triggers_barrier=ptr_triggers_barrier,
        is_group=is_group,
        split_unit=split_unit,
        observation_revision=observation_revision,
        target_tie_rule_version=target_tie_rule_version,
        target_positive_mask=target_positive_mask,
        target_loss_suppressed=target_loss_suppressed,
        target_equal_flip=target_equal_flip,
        target_legacy_kept_switch=target_legacy_kept_switch,
        target_outside_tie_set=target_outside_tie_set,
        target_outside_entity_list=target_outside_entity_list,
        target_post_gap_focus_uncertain=target_post_gap_focus_uncertain,
        target_present_keeps=target_present_keeps,
        target_in_fight=target_in_fight,
        target_tick_dt_ms=target_tick_dt_ms,
        target_helper_sees_fight=target_helper_sees_fight,
        target_stay_best_outside_tie=target_stay_best_outside_tie,
        target_stay_worse_rank=target_stay_worse_rank,
        target_entity_rank=target_entity_rank,
        target_best_rank=target_best_rank,
        target_tie_size=target_tie_size,
        target_rule_anchor_slot=target_rule_anchor_slot,
        target_rule_ptr=target_rule_ptr,
        target_rule_tie_mask=target_rule_tie_mask,
        target_role_code=target_role_code,
        target_current_entity_slot=target_current_entity_slot,
        target_tank_entity_slot=target_tank_entity_slot,
        target_tank_assist_slot=target_tank_assist_slot,
        post_death_return=resolved_post_death_return,
        dead_or_unconscious=resolved_dead_or_unconscious,
        wrong_place=resolved_wrong_place,
        recording_name=recording_name,
        recording_deaths=resolved_recording_deaths,
    )


def build_window_index(
    episodes: Sequence[PreparedEpisode],
    *,
    burn_in: int,
    train_len: int,
    stride: int,
) -> list[tuple[int, int]]:
    """Build `(episode_idx, start_offset)` windows strictly within each episode.

    Each window spans `[start - burn_in, start + train_len)` where `start` is the start of the
    supervised suffix. When `start < burn_in`, the leading burn-in slots are zero-padded and
    masked out via `valid_step = False`, so every supervised frame from tick 0 onward is covered
    without ever crossing episode boundaries.
    """
    if burn_in < 0 or train_len <= 0 or stride <= 0:
        raise ValueError(f"Invalid window params: burn_in={burn_in}, train_len={train_len}")
    windows: list[tuple[int, int]] = []
    for ep_idx, ep in enumerate(episodes):
        if ep.length == 0:
            continue
        # Only include windows that contain at least one supervised tick (weight > 0) in suffix
        starts = list(range(0, ep.length, stride))
        if ep.length > train_len and starts[-1] + train_len < ep.length:
            starts.append(ep.length - train_len)
        for sup_start in starts:
            sup_end = min(ep.length, sup_start + train_len)
            if float(ep.sample_weight[sup_start:sup_end].sum()) > 0.0:
                windows.append((ep_idx, sup_start))
    return windows


def collate_windows(
    episodes: Sequence[PreparedEpisode],
    window_specs: Sequence[tuple[int, int]],
    *,
    burn_in: int,
    train_len: int,
    device: torch.device | str = "cpu",
) -> BCChunkBatch:
    """Collate `(episode_idx, sup_start)` specs into a `[B, burn_in + train_len, ...]` tensor batch.

    Left-pads missing burn-in prefix when `sup_start < burn_in` and right-pads missing suffix when
    `sup_start + train_len > ep.length`, marking padded slots with `valid_step = False` and
    `sample_weight = 0.0`.
    """
    bsz = len(window_specs)
    win = burn_in + train_len

    self_vec = np.zeros((bsz, win, SELF_DIM), dtype=np.float32)
    entities = np.zeros((bsz, win, MAX_NEARBY_ACTORS, ENTITY_DIM), dtype=np.float32)
    entity_mask = np.zeros((bsz, win, MAX_NEARBY_ACTORS), dtype=np.bool_)
    group = np.zeros((bsz, win, MAX_GROUP_MEMBERS, GROUP_DIM), dtype=np.float32)
    group_mask = np.zeros((bsz, win, MAX_GROUP_MEMBERS), dtype=np.bool_)
    recurrent_reset = np.zeros((bsz, win), dtype=np.bool_)

    loco_mode = np.zeros((bsz, win), dtype=np.int64)
    steer = np.zeros((bsz, win, STEER_DIM), dtype=np.float32)
    target_ptr = np.zeros((bsz, win), dtype=np.int64)
    auto_attack = np.zeros((bsz, win), dtype=np.int64)
    ability = np.zeros((bsz, win), dtype=np.int64)
    posture = np.zeros((bsz, win), dtype=np.int64)

    loco_mask = np.zeros((bsz, win, LOCOMOTION_MODE_DIM), dtype=np.bool_)
    loco_mask[:, :, 0] = True
    steer_active = np.zeros((bsz, win), dtype=np.bool_)
    ptr_mask = np.zeros((bsz, win, TARGET_PTR_DIM), dtype=np.bool_)
    ptr_mask[:, :, 0] = True
    atk_mask = np.zeros((bsz, win, AUTO_ATTACK_DIM), dtype=np.bool_)
    atk_mask[:, :, 0] = True
    ab_mask = np.zeros((bsz, win, ABILITY_DIM), dtype=np.bool_)
    ab_mask[:, :, 0] = True
    pos_mask = np.zeros((bsz, win, POSTURE_DIM), dtype=np.bool_)
    pos_mask[:, :, 0] = True

    sample_weight = np.zeros((bsz, win), dtype=np.float32)
    is_human = np.zeros((bsz, win), dtype=np.bool_)
    valid_step = np.zeros((bsz, win), dtype=np.bool_)
    multi_target_choice = np.zeros((bsz, win), dtype=np.bool_)
    pre_atk_mask = np.zeros((bsz, win, AUTO_ATTACK_DIM), dtype=np.bool_)
    pre_atk_mask[:, :, 0] = True
    pre_ab_mask = np.zeros((bsz, win, ABILITY_DIM), dtype=np.bool_)
    pre_ab_mask[:, :, 0] = True
    ptr_barrier = np.zeros((bsz, win, TARGET_PTR_DIM), dtype=np.bool_)
    ptr_pos_mask = np.zeros((bsz, win, TARGET_PTR_DIM), dtype=np.bool_)
    ptr_loss_suppressed = np.zeros((bsz, win), dtype=np.bool_)
    exclude_from_loss = np.zeros((bsz, win), dtype=np.bool_)

    for b, (ep_idx, sup_start) in enumerate(window_specs):
        ep = episodes[ep_idx]
        raw_start = sup_start - burn_in
        ep_start = max(0, raw_start)
        dst_start = ep_start - raw_start  # > 0 when left-padding burn-in
        ep_end = min(ep.length, sup_start + train_len)
        count = ep_end - ep_start
        if count <= 0:
            continue
        dst_end = dst_start + count

        self_vec[b, dst_start:dst_end] = ep.self_vec[ep_start:ep_end]
        entities[b, dst_start:dst_end] = ep.entities[ep_start:ep_end]
        entity_mask[b, dst_start:dst_end] = ep.entity_mask[ep_start:ep_end]
        group[b, dst_start:dst_end] = ep.group[ep_start:ep_end]
        group_mask[b, dst_start:dst_end] = ep.group_mask[ep_start:ep_end]
        recurrent_reset[b, dst_start:dst_end] = ep.recurrent_reset[ep_start:ep_end]
        # Force reset on first valid tick of a left-padded window so zero padding doesn't pollute h
        if dst_start > 0:
            recurrent_reset[b, dst_start] = True

        loco_mode[b, dst_start:dst_end] = ep.locomotion_mode[ep_start:ep_end]
        steer[b, dst_start:dst_end] = ep.steer[ep_start:ep_end]
        target_ptr[b, dst_start:dst_end] = ep.target_ptr[ep_start:ep_end]
        auto_attack[b, dst_start:dst_end] = ep.auto_attack[ep_start:ep_end]
        ability[b, dst_start:dst_end] = ep.ability[ep_start:ep_end]
        posture[b, dst_start:dst_end] = ep.posture[ep_start:ep_end]

        loco_mask[b, dst_start:dst_end] = ep.locomotion_mask[ep_start:ep_end]
        steer_active[b, dst_start:dst_end] = ep.steer_active[ep_start:ep_end]
        ptr_mask[b, dst_start:dst_end] = ep.target_ptr_mask[ep_start:ep_end]
        atk_mask[b, dst_start:dst_end] = ep.auto_attack_mask[ep_start:ep_end]
        ab_mask[b, dst_start:dst_end] = ep.ability_mask[ep_start:ep_end]
        pos_mask[b, dst_start:dst_end] = ep.posture_mask[ep_start:ep_end]

        sample_weight[b, dst_start:dst_end] = ep.sample_weight[ep_start:ep_end]
        is_human[b, dst_start:dst_end] = ep.is_human[ep_start:ep_end]
        valid_step[b, dst_start:dst_end] = True
        if ep.multi_target_choice is not None:
            multi_target_choice[b, dst_start:dst_end] = ep.multi_target_choice[ep_start:ep_end]
        pre_atk_mask[b, dst_start:dst_end] = (
            ep.pre_auto_attack_mask[ep_start:ep_end]
            if ep.pre_auto_attack_mask is not None
            else ep.auto_attack_mask[ep_start:ep_end]
        )
        pre_ab_mask[b, dst_start:dst_end] = (
            ep.pre_ability_mask[ep_start:ep_end]
            if ep.pre_ability_mask is not None
            else ep.ability_mask[ep_start:ep_end]
        )
        if ep.ptr_triggers_barrier is not None:
            ptr_barrier[b, dst_start:dst_end] = ep.ptr_triggers_barrier[ep_start:ep_end]
        if ep.target_positive_mask is not None:
            ptr_pos_mask[b, dst_start:dst_end] = ep.target_positive_mask[ep_start:ep_end]
        else:
            lbls = ep.target_ptr[ep_start:ep_end]
            for k_idx, lbl in enumerate(lbls):
                if 0 <= int(lbl) < TARGET_PTR_DIM:
                    ptr_pos_mask[b, dst_start + k_idx, int(lbl)] = True
        if ep.target_loss_suppressed is not None:
            ptr_loss_suppressed[b, dst_start:dst_end] = ep.target_loss_suppressed[ep_start:ep_end]
        if ep.post_death_return is not None:
            exclude_from_loss[b, dst_start:dst_end] |= ep.post_death_return[ep_start:ep_end]
        if ep.dead_or_unconscious is not None:
            exclude_from_loss[b, dst_start:dst_end] |= ep.dead_or_unconscious[ep_start:ep_end]
        if ep.wrong_place is not None:
            exclude_from_loss[b, dst_start:dst_end] |= ep.wrong_place[ep_start:ep_end]

    dev = torch.device(device)
    return BCChunkBatch(
        self_vec=torch.from_numpy(self_vec).to(dev),
        entities=torch.from_numpy(entities).to(dev),
        entity_mask=torch.from_numpy(entity_mask).to(dev),
        group=torch.from_numpy(group).to(dev),
        group_mask=torch.from_numpy(group_mask).to(dev),
        recurrent_reset=torch.from_numpy(recurrent_reset).to(dev),
        locomotion_mode=torch.from_numpy(loco_mode).to(dev),
        steer=torch.from_numpy(steer).to(dev),
        target_ptr=torch.from_numpy(target_ptr).to(dev),
        auto_attack=torch.from_numpy(auto_attack).to(dev),
        ability=torch.from_numpy(ability).to(dev),
        posture=torch.from_numpy(posture).to(dev),
        locomotion_mask=torch.from_numpy(loco_mask).to(dev),
        steer_active=torch.from_numpy(steer_active).to(dev),
        target_ptr_mask=torch.from_numpy(ptr_mask).to(dev),
        auto_attack_mask=torch.from_numpy(atk_mask).to(dev),
        ability_mask=torch.from_numpy(ab_mask).to(dev),
        posture_mask=torch.from_numpy(pos_mask).to(dev),
        sample_weight=torch.from_numpy(sample_weight).to(dev),
        is_human=torch.from_numpy(is_human).to(dev),
        valid_step=torch.from_numpy(valid_step).to(dev),
        multi_target_choice=torch.from_numpy(multi_target_choice).to(dev),
        pre_auto_attack_mask=torch.from_numpy(pre_atk_mask).to(dev),
        pre_ability_mask=torch.from_numpy(pre_ab_mask).to(dev),
        ptr_triggers_barrier=torch.from_numpy(ptr_barrier).to(dev),
        target_positive_mask=torch.from_numpy(ptr_pos_mask).to(dev),
        target_loss_suppressed=torch.from_numpy(ptr_loss_suppressed).to(dev),
        exclude_from_loss=torch.from_numpy(exclude_from_loss).to(dev),
    )


def _masked_head_ce(
    logits: Tensor,  # [B, T, C]
    labels: Tensor,  # [B, T]
    mask: Tensor,  # bool[B, T, C]
    base_weight: Tensor,  # float[B, T] (already 0 on padded/Model/fallback steps)
    is_human: Tensor,  # bool[B, T]
    *,
    non_noop_weight: float,
    pred_mask: Tensor | None = None,
    suppress_loss: Tensor | None = None,  # bool[B, T]
) -> tuple[Tensor, int, int, int, int, Tensor, Tensor]:
    """Compute masked weighted CE, dropping & counting mask-forbidden labels per head.

    When `pred_mask` is provided, greedy predictions and accuracy counts are decoded under
    `pred_mask` (e.g., the model's own target-mutation barrier) while CE loss remains
    supervised under `mask`. When `suppress_loss` is True (e.g. post-death walk-back,
    wrong-place, or dead/unconscious ticks), loss and accuracy counts skip those ticks while
    `valid_mask` still reflects `base_weight > 0` so downstream grading can report with and
    without left-out ticks.

    Returns `(loss_scalar, masked_human_cnt, masked_total_cnt, correct_cnt, valid_cnt, preds,
    valid_mask)`.
    """
    num_classes = logits.shape[-1]
    supervised = base_weight > 0.0
    in_bounds = (labels >= 0) & (labels < num_classes)
    safe_labels = labels.clamp(0, num_classes - 1)
    label_allowed = mask.gather(-1, safe_labels.unsqueeze(-1)).squeeze(-1)

    valid = supervised & in_bounds & label_allowed
    forbidden = supervised & (~valid)
    masked_total_cnt = int(forbidden.sum().item())
    masked_human_cnt = int((forbidden & is_human).sum().item())
    loss_active = valid if suppress_loss is None else (valid & (~suppress_loss))

    safe_logits = masked_logits(logits, mask)
    log_probs = F.log_softmax(safe_logits, dim=-1)
    nll = -log_probs.gather(-1, safe_labels.unsqueeze(-1)).squeeze(-1)

    # Zero out forbidden/unsupervised/excluded frames BEFORE multiplying so NaN/Inf never leak.
    nll = torch.where(loss_active, nll, torch.zeros_like(nll))
    event_mult = torch.where(
        safe_labels > 0,
        torch.full_like(base_weight, float(non_noop_weight)),
        torch.ones_like(base_weight),
    )
    eff_weight = torch.where(loss_active, base_weight * event_mult, torch.zeros_like(base_weight))
    denom = eff_weight.sum()
    if float(denom.item()) > 0.0:
        loss = (nll * eff_weight).sum() / denom
    else:
        # Keep gradient graph attached with zero contribution so `.backward()` never fails
        loss = safe_logits.sum() * 0.0

    eval_logits = safe_logits if pred_mask is None else masked_logits(logits, pred_mask)
    preds = eval_logits.argmax(dim=-1)
    correct_cnt = int(((preds == safe_labels) & loss_active).sum().item())
    valid_cnt = int(loss_active.sum().item())
    return loss, masked_human_cnt, masked_total_cnt, correct_cnt, valid_cnt, preds, valid


def _masked_head_set_loss(
    logits: Tensor,  # [B, T, C]
    labels: Tensor,  # [B, T]
    mask: Tensor,  # bool[B, T, C]
    positive_mask: Tensor,  # bool[B, T, C]
    suppress_loss: Tensor,  # bool[B, T]
    base_weight: Tensor,  # float[B, T]
    is_human: Tensor,  # bool[B, T]
    *,
    non_noop_weight: float,
) -> tuple[Tensor, int, int, int, int, Tensor, Tensor]:
    """Compute multi-positive set loss `-log sum_{k in S} p_k` with equal-flip suppression.

    - Identical to `_masked_head_ce` when `|S| == 1` and `suppress_loss` is False.
    - When `suppress_loss` is True (recorded flip between equal tied opponents), contributes zero
      target loss while preserving `valid` in the returned mask so downstream evaluation still
      counts `suppressed_equal_flips` and checks `wrong_rank_count`.
    """
    num_classes = logits.shape[-1]
    supervised = base_weight > 0.0
    in_bounds = (labels >= 0) & (labels < num_classes)
    safe_labels = labels.clamp(0, num_classes - 1)
    label_allowed = mask.gather(-1, safe_labels.unsqueeze(-1)).squeeze(-1)

    valid = supervised & in_bounds & label_allowed
    forbidden = supervised & (~valid)
    masked_total_cnt = int(forbidden.sum().item())
    masked_human_cnt = int((forbidden & is_human).sum().item())

    loss_active = valid & (~suppress_loss)
    gt_one_hot = F.one_hot(safe_labels, num_classes=num_classes).bool()
    allowed_pos = positive_mask & mask
    has_allowed_pos = allowed_pos.any(dim=-1, keepdim=True)
    eff_pos = torch.where(has_allowed_pos, allowed_pos, gt_one_hot & mask)

    safe_logits = masked_logits(logits, mask)
    log_probs = F.log_softmax(safe_logits.float(), dim=-1)
    safe_pos = torch.where(loss_active.unsqueeze(-1), eff_pos, gt_one_hot)
    neg_inf = torch.full_like(log_probs, float("-inf"))
    set_log_prob = torch.logsumexp(torch.where(safe_pos, log_probs, neg_inf), dim=-1)
    nll = (-set_log_prob).clamp_min(0.0)

    nll = torch.where(loss_active, nll, torch.zeros_like(nll))
    event_mult = torch.where(
        safe_labels > 0,
        torch.full_like(base_weight, float(non_noop_weight)),
        torch.ones_like(base_weight),
    )
    eff_weight = torch.where(loss_active, base_weight * event_mult, torch.zeros_like(base_weight))
    denom = eff_weight.sum()
    if float(denom.item()) > 0.0:
        loss = (nll * eff_weight).sum() / denom
    else:
        loss = safe_logits.sum() * 0.0

    preds = safe_logits.argmax(dim=-1)
    pred_in_pos = eff_pos.gather(-1, preds.unsqueeze(-1)).squeeze(-1)
    correct_cnt = int((pred_in_pos & loss_active).sum().item())
    valid_cnt = int(loss_active.sum().item())
    return loss, masked_human_cnt, masked_total_cnt, correct_cnt, valid_cnt, preds, valid


def compute_bc_chunk_loss(
    model: TacticalPolicyNet,
    batch: BCChunkBatch,
    cfg: BCTrainConfig,
    *,
    collect_preds: bool = False,
) -> tuple[Tensor, dict[str, Any]]:
    """Run `burn_in` (`no_grad`) + `train_len` (grad) forward pass and compute masked BC loss."""
    bsz = batch.self_vec.shape[0]
    burn_in = cfg.burn_in
    device = batch.self_vec.device
    use_bf16 = bool(cfg.use_bf16 and device.type == "cuda" and torch.cuda.is_bf16_supported())

    h = model.initial_hidden(bsz, device=device)
    if burn_in > 0:
        with (
            torch.no_grad(),
            torch.autocast(device_type=device.type, dtype=torch.bfloat16, enabled=use_bf16),
        ):
            _, h = model.forward_sequence(
                batch.self_vec[:, :burn_in],
                batch.entities[:, :burn_in],
                batch.entity_mask[:, :burn_in],
                batch.group[:, :burn_in],
                batch.group_mask[:, :burn_in],
                h,
                batch.recurrent_reset[:, :burn_in],
            )
        h = h.detach().float()

    with torch.autocast(device_type=device.type, dtype=torch.bfloat16, enabled=use_bf16):
        out: PolicyOutputs
        out, _ = model.forward_sequence(
            batch.self_vec[:, burn_in:],
            batch.entities[:, burn_in:],
            batch.entity_mask[:, burn_in:],
            batch.group[:, burn_in:],
            batch.group_mask[:, burn_in:],
            h,
            batch.recurrent_reset[:, burn_in:],
        )

    # Slice labels/masks to the supervised suffix `[burn_in:]`
    sup_valid = batch.valid_step[:, burn_in:]
    base_w = torch.where(
        sup_valid,
        batch.sample_weight[:, burn_in:],
        torch.zeros_like(batch.sample_weight[:, burn_in:]),
    )
    excl_loss = (
        batch.exclude_from_loss[:, burn_in:]
        if batch.exclude_from_loss is not None
        else torch.zeros_like(sup_valid)
    )
    is_human = batch.is_human[:, burn_in:]

    loco_labels = batch.locomotion_mode[:, burn_in:]
    steer_targets = batch.steer[:, burn_in:]
    steer_act = batch.steer_active[:, burn_in:]
    ptr_labels = batch.target_ptr[:, burn_in:]
    atk_labels = batch.auto_attack[:, burn_in:]
    ab_labels = batch.ability[:, burn_in:]
    pos_labels = batch.posture[:, burn_in:]

    mode_loss, mh_mode, mt_mode, c_mode, n_mode, mode_preds, mode_valid = _masked_head_ce(
        out.locomotion_logits,
        loco_labels,
        batch.locomotion_mask[:, burn_in:],
        base_w,
        is_human,
        non_noop_weight=1.0,
        suppress_loss=excl_loss,
    )
    if (
        cfg.use_tie_set_loss
        and batch.target_positive_mask is not None
        and batch.target_loss_suppressed is not None
    ):
        ptr_loss, mh_ptr, mt_ptr, c_ptr, n_ptr, ptr_preds, ptr_valid = _masked_head_set_loss(
            out.target_logits,
            ptr_labels,
            batch.target_ptr_mask[:, burn_in:],
            batch.target_positive_mask[:, burn_in:],
            batch.target_loss_suppressed[:, burn_in:] | excl_loss,
            base_w,
            is_human,
            non_noop_weight=cfg.non_noop_weight,
        )
    else:
        ptr_loss, mh_ptr, mt_ptr, c_ptr, n_ptr, ptr_preds, ptr_valid = _masked_head_ce(
            out.target_logits,
            ptr_labels,
            batch.target_ptr_mask[:, burn_in:],
            base_w,
            is_human,
            non_noop_weight=cfg.non_noop_weight,
            suppress_loss=excl_loss,
        )
    # Decode combat predictions under the model's own chosen target barrier (leaving AttackOff
    # unmasked), matching live serving and the causal simple baseline.
    model_target_changed = (
        batch.ptr_triggers_barrier[:, burn_in:].gather(-1, ptr_preds.unsqueeze(-1)).squeeze(-1)
    )
    own_atk_mask = batch.pre_auto_attack_mask[:, burn_in:].clone()
    own_atk_mask[:, :, 1] &= ~model_target_changed
    own_ab_mask = batch.pre_ability_mask[:, burn_in:].clone()
    own_ab_mask[:, :, 1:] &= ~model_target_changed.unsqueeze(-1)

    atk_loss, mh_atk, mt_atk, c_atk, n_atk, atk_preds, atk_valid = _masked_head_ce(
        out.auto_attack_logits,
        atk_labels,
        batch.auto_attack_mask[:, burn_in:],
        base_w,
        is_human,
        non_noop_weight=cfg.non_noop_weight,
        pred_mask=own_atk_mask,
        suppress_loss=excl_loss,
    )
    ab_loss, mh_ab, mt_ab, c_ab, n_ab, ab_preds, ab_valid = _masked_head_ce(
        out.ability_logits,
        ab_labels,
        batch.ability_mask[:, burn_in:],
        base_w,
        is_human,
        non_noop_weight=cfg.non_noop_weight,
        pred_mask=own_ab_mask,
        suppress_loss=excl_loss,
    )
    pos_loss, mh_pos, mt_pos, c_pos, n_pos, pos_preds, pos_valid = _masked_head_ce(
        out.posture_logits,
        pos_labels,
        batch.posture_mask[:, burn_in:],
        base_w,
        is_human,
        non_noop_weight=cfg.non_noop_weight,
        suppress_loss=excl_loss,
    )

    # Continuous Steer Huber loss ONLY where mode == Steer (1) & steer_active & weight > 0 & kept
    steer_mask = (base_w > 0.0) & (~excl_loss) & (loco_labels == 1) & steer_act
    steer_pred_f = out.steer_mean.float()
    steer_err = F.huber_loss(
        steer_pred_f, steer_targets.float(), reduction="none", delta=cfg.huber_delta
    ).mean(dim=-1)
    steer_w = torch.where(steer_mask, base_w, torch.zeros_like(base_w))
    steer_denom = steer_w.sum()
    if float(steer_denom.item()) > 0.0:
        steer_loss = (steer_err * steer_w).sum() / steer_denom
        steer_sq = (steer_pred_f - steer_targets.float()).pow(2).mean(dim=-1)
        steer_mse_sum = float((steer_sq * steer_mask.float()).sum().item())
        steer_cnt = int(steer_mask.sum().item())
    else:
        steer_loss = steer_pred_f.sum() * 0.0
        steer_mse_sum = 0.0
        steer_cnt = 0

    total_loss = (
        cfg.w_mode * mode_loss
        + cfg.w_steer * steer_loss
        + cfg.w_ptr * ptr_loss
        + cfg.w_atk * atk_loss
        + cfg.w_ab * ab_loss
        + cfg.w_pos * pos_loss
    )

    # Rare-event recall counts: Taunt, Assist, Sit, target switch
    taunt_pos = ab_valid & (ab_labels == TAUNT_ABILITY_LABEL)
    assist_pos = (
        ptr_valid
        & (ptr_labels >= TARGET_PTR_ASSIST_OFFSET)
        & (ptr_labels < TARGET_PTR_ENTITY_OFFSET)
    )
    sit_pos = pos_valid & (pos_labels == 2)
    switch_pos = ptr_valid & (ptr_labels > 0)

    def _cls_counts(
        valid_m: Tensor,
        labels_t: Tensor,
        preds_t: Tensor,
        pos_cond: Tensor,
        pred_cond: Tensor,
        *,
        exact_match: bool = False,
    ) -> dict[str, int]:
        sup = valid_m & pos_cond
        prd = valid_m & pred_cond
        tp_m = (sup & prd & (preds_t == labels_t)) if exact_match else (sup & prd)
        fp_m = prd & (~tp_m)
        return {
            "support": int(sup.sum().item()),
            "predicted": int(prd.sum().item()),
            "tp": int(tp_m.sum().item()),
            "fp": int(fp_m.sum().item()),
            "valid": int(valid_m.sum().item()),
        }

    action_counts: dict[str, dict[str, int]] = {}
    for idx, name in enumerate(LOCOMOTION_MODES):
        action_counts[f"loco:{name}"] = _cls_counts(
            mode_valid, loco_labels, mode_preds, loco_labels == idx, mode_preds == idx
        )
    action_counts["target:switch"] = _cls_counts(
        ptr_valid, ptr_labels, ptr_preds, ptr_labels > 0, ptr_preds > 0, exact_match=True
    )
    action_counts["target:clear"] = _cls_counts(
        ptr_valid,
        ptr_labels,
        ptr_preds,
        ptr_labels == TARGET_PTR_CLEAR,
        ptr_preds == TARGET_PTR_CLEAR,
    )
    action_counts["target:assist"] = _cls_counts(
        ptr_valid,
        ptr_labels,
        ptr_preds,
        (ptr_labels >= TARGET_PTR_ASSIST_OFFSET) & (ptr_labels < TARGET_PTR_ENTITY_OFFSET),
        (ptr_preds >= TARGET_PTR_ASSIST_OFFSET) & (ptr_preds < TARGET_PTR_ENTITY_OFFSET),
        exact_match=True,
    )
    action_counts["target:entity"] = _cls_counts(
        ptr_valid,
        ptr_labels,
        ptr_preds,
        ptr_labels >= TARGET_PTR_ENTITY_OFFSET,
        ptr_preds >= TARGET_PTR_ENTITY_OFFSET,
        exact_match=True,
    )
    multi_ptr_valid = ptr_valid & batch.multi_target_choice[:, burn_in:]
    action_counts["target:choice_multi"] = _cls_counts(
        multi_ptr_valid,
        ptr_labels,
        ptr_preds,
        ptr_labels > 0,
        ptr_preds > 0,
        exact_match=True,
    )
    action_counts["auto_attack:AttackOn"] = _cls_counts(
        atk_valid, atk_labels, atk_preds, atk_labels == 1, atk_preds == 1
    )
    action_counts["auto_attack:AttackOff"] = _cls_counts(
        atk_valid, atk_labels, atk_preds, atk_labels == 2, atk_preds == 2
    )
    for idx, name in enumerate(ABILITY_SLOTS, start=1):
        action_counts[f"ability:{name}"] = _cls_counts(
            ab_valid, ab_labels, ab_preds, ab_labels == idx, ab_preds == idx
        )
    action_counts["posture:Stand"] = _cls_counts(
        pos_valid, pos_labels, pos_preds, pos_labels == 1, pos_preds == 1
    )
    action_counts["posture:Sit"] = _cls_counts(
        pos_valid, pos_labels, pos_preds, pos_labels == 2, pos_preds == 2
    )

    stats: dict[str, Any] = {
        "loss": float(total_loss.detach().item()),
        "supervised_steps": int(((base_w > 0.0) & (~excl_loss)).sum().item()),
        "correct": {
            "locomotion_mode": c_mode,
            "target_ptr": c_ptr,
            "auto_attack": c_atk,
            "ability": c_ab,
            "posture": c_pos,
        },
        "total": {
            "locomotion_mode": n_mode,
            "target_ptr": n_ptr,
            "auto_attack": n_atk,
            "ability": n_ab,
            "posture": n_pos,
        },
        "masked_human": {
            "locomotion_mode": mh_mode,
            "target_ptr": mh_ptr,
            "auto_attack": mh_atk,
            "ability": mh_ab,
            "posture": mh_pos,
        },
        "masked_total": {
            "locomotion_mode": mt_mode,
            "target_ptr": mt_ptr,
            "auto_attack": mt_atk,
            "ability": mt_ab,
            "posture": mt_pos,
        },
        "steer_mse_sum": steer_mse_sum,
        "steer_cnt": steer_cnt,
        "rare_hits": {
            "taunt": int((taunt_pos & (ab_preds == TAUNT_ABILITY_LABEL)).sum().item()),
            "assist": int((assist_pos & (ptr_preds == ptr_labels)).sum().item()),
            "sit": int((sit_pos & (pos_preds == 2)).sum().item()),
            "target_switch": int((switch_pos & (ptr_preds == ptr_labels)).sum().item()),
        },
        "rare_total": {
            "taunt": int(taunt_pos.sum().item()),
            "assist": int(assist_pos.sum().item()),
            "sit": int(sit_pos.sum().item()),
            "target_switch": int(switch_pos.sum().item()),
        },
        "action_counts": action_counts,
    }
    if collect_preds:
        stats["_batch_preds"] = {
            "mode_pred": mode_preds.detach().cpu().numpy(),
            "mode_valid": mode_valid.detach().cpu().numpy(),
            "ptr_pred": ptr_preds.detach().cpu().numpy(),
            "ptr_valid": ptr_valid.detach().cpu().numpy(),
            "atk_pred": atk_preds.detach().cpu().numpy(),
            "atk_valid": atk_valid.detach().cpu().numpy(),
            "ab_pred": ab_preds.detach().cpu().numpy(),
            "ab_valid": ab_valid.detach().cpu().numpy(),
            "pos_pred": pos_preds.detach().cpu().numpy(),
            "pos_valid": pos_valid.detach().cpu().numpy(),
        }
    return total_loss, stats


def _aggregate_stats(chunk_stats: Sequence[dict[str, Any]]) -> BCEvalMetrics:
    metrics = BCEvalMetrics()
    if not chunk_stats:
        return metrics
    weighted_loss_sum = 0.0
    correct = {h: 0 for h in HEAD_NAMES}
    total = {h: 0 for h in HEAD_NAMES}
    masked_human = {h: 0 for h in HEAD_NAMES}
    masked_total = {h: 0 for h in HEAD_NAMES}
    rare_hits = {"taunt": 0, "assist": 0, "sit": 0, "target_switch": 0}
    rare_total = {"taunt": 0, "assist": 0, "sit": 0, "target_switch": 0}
    steer_mse_sum = 0.0
    steer_cnt = 0
    agg_actions: dict[str, dict[str, int]] = {}

    for st in chunk_stats:
        steps = int(st["supervised_steps"])
        weighted_loss_sum += float(st["loss"]) * steps
        metrics.supervised_steps += steps
        steer_mse_sum += st["steer_mse_sum"]
        steer_cnt += st["steer_cnt"]
        for h in HEAD_NAMES:
            correct[h] += st["correct"][h]
            total[h] += st["total"][h]
            masked_human[h] += st["masked_human"][h]
            masked_total[h] += st["masked_total"][h]
        for r in rare_hits:
            rare_hits[r] += st["rare_hits"][r]
            rare_total[r] += st["rare_total"][r]
        for action_name, counts in st.get("action_counts", {}).items():
            dst = agg_actions.setdefault(
                action_name, {"support": 0, "predicted": 0, "tp": 0, "fp": 0, "valid": 0}
            )
            dst["support"] += int(counts["support"])
            dst["predicted"] += int(counts["predicted"])
            dst["tp"] += int(counts["tp"])
            dst["fp"] += int(counts["fp"])
            dst["valid"] += int(counts["valid"])

    metrics.loss = (
        weighted_loss_sum / metrics.supervised_steps if metrics.supervised_steps > 0 else 0.0
    )
    metrics.steer_mse = steer_mse_sum / steer_cnt if steer_cnt > 0 else 0.0
    metrics.head_accuracy = {
        h: (correct[h] / total[h] if total[h] > 0 else 0.0) for h in HEAD_NAMES
    }
    metrics.masked_human_action_count = masked_human
    metrics.masked_total_action_count = masked_total
    metrics.rare_recall = {
        r: (rare_hits[r] / rare_total[r] if rare_total[r] > 0 else 0.0) for r in rare_hits
    }
    metrics.action_metrics = {
        name: ActionClassMetrics(
            support=c["support"],
            predicted=c["predicted"],
            true_positives=c["tp"],
            false_positives=c["fp"],
            recall=(c["tp"] / c["support"] if c["support"] > 0 else None),
            precision=(c["tp"] / c["predicted"] if c["predicted"] > 0 else None),
            fp_rate=(c["fp"] / (c["valid"] - c["support"]) if c["valid"] > c["support"] else 0.0),
        )
        for name, c in agg_actions.items()
    }
    return metrics


@dataclass(slots=True)
class EpisodeActionPredictions:
    """Tick-aligned masked predictions across discrete heads inside one contiguous episode."""

    length: int
    filled: np.ndarray  # bool[L]
    mode_pred: np.ndarray  # int64[L]
    mode_valid: np.ndarray  # bool[L]
    ptr_pred: np.ndarray  # int64[L]
    ptr_valid: np.ndarray  # bool[L]
    atk_pred: np.ndarray  # int64[L]
    atk_valid: np.ndarray  # bool[L]
    ab_pred: np.ndarray  # int64[L]
    ab_valid: np.ndarray  # bool[L]
    pos_pred: np.ndarray  # int64[L]
    pos_valid: np.ndarray  # bool[L]

    @classmethod
    def empty(cls, length: int) -> EpisodeActionPredictions:
        return cls(
            length=length,
            filled=np.zeros(length, dtype=np.bool_),
            mode_pred=np.zeros(length, dtype=np.int64),
            mode_valid=np.zeros(length, dtype=np.bool_),
            ptr_pred=np.zeros(length, dtype=np.int64),
            ptr_valid=np.zeros(length, dtype=np.bool_),
            atk_pred=np.zeros(length, dtype=np.int64),
            atk_valid=np.zeros(length, dtype=np.bool_),
            ab_pred=np.zeros(length, dtype=np.int64),
            ab_valid=np.zeros(length, dtype=np.bool_),
            pos_pred=np.zeros(length, dtype=np.int64),
            pos_valid=np.zeros(length, dtype=np.bool_),
        )


def _record_batch_predictions(
    ep_preds: Sequence[EpisodeActionPredictions],
    episodes: Sequence[PreparedEpisode],
    batch_specs: Sequence[tuple[int, int]],
    train_len: int,
    batch_preds: dict[str, np.ndarray],
) -> None:
    """Write per-window suffix predictions into per-episode buffers without double-counting."""
    for b_idx, (ep_idx, sup_start) in enumerate(batch_specs):
        ep = episodes[ep_idx]
        dst = ep_preds[ep_idx]
        sup_end = min(ep.length, sup_start + train_len)
        for k, t in enumerate(range(sup_start, sup_end)):
            if dst.filled[t]:
                continue
            dst.filled[t] = True
            dst.mode_pred[t] = int(batch_preds["mode_pred"][b_idx, k])
            dst.mode_valid[t] = bool(batch_preds["mode_valid"][b_idx, k])
            dst.ptr_pred[t] = int(batch_preds["ptr_pred"][b_idx, k])
            dst.ptr_valid[t] = bool(batch_preds["ptr_valid"][b_idx, k])
            dst.atk_pred[t] = int(batch_preds["atk_pred"][b_idx, k])
            dst.atk_valid[t] = bool(batch_preds["atk_valid"][b_idx, k])
            dst.ab_pred[t] = int(batch_preds["ab_pred"][b_idx, k])
            dst.ab_valid[t] = bool(batch_preds["ab_valid"][b_idx, k])
            dst.pos_pred[t] = int(batch_preds["pos_pred"][b_idx, k])
            dst.pos_valid[t] = bool(batch_preds["pos_valid"][b_idx, k])


def _align_baseline_predictions(
    episodes: Sequence[PreparedEpisode],
    model_ep_preds: Sequence[EpisodeActionPredictions],
) -> list[EpisodeActionPredictions] | None:
    """Align each episode's causal baseline predictions to the exact valid ticks evaluated."""
    if not episodes or all(ep.baseline_preds is None for ep in episodes):
        return None
    aligned: list[EpisodeActionPredictions] = []
    for ep, m_pred in zip(episodes, model_ep_preds, strict=True):
        dst = EpisodeActionPredictions.empty(ep.length)
        dst.filled[:] = m_pred.filled
        dst.mode_valid[:] = m_pred.mode_valid
        dst.ptr_valid[:] = m_pred.ptr_valid
        dst.atk_valid[:] = m_pred.atk_valid
        dst.ab_valid[:] = m_pred.ab_valid
        dst.pos_valid[:] = m_pred.pos_valid
        if ep.baseline_preds is not None:
            dst.mode_pred[:] = ep.baseline_preds.mode_pred
            dst.ptr_pred[:] = ep.baseline_preds.ptr_pred
            dst.atk_pred[:] = ep.baseline_preds.atk_pred
            dst.ab_pred[:] = ep.baseline_preds.ab_pred
            dst.pos_pred[:] = ep.baseline_preds.pos_pred
        aligned.append(dst)
    return aligned


def compute_exact_action_metrics(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
) -> dict[str, ActionClassMetrics]:
    """Compute exact-tick per-action metrics (including `loco:*` and `target:choice_multi`)."""
    if len(episodes) != len(ep_preds):
        raise ValueError("episodes and ep_preds must have identical lengths")

    action_keys: list[str] = [
        *(f"loco:{name}" for name in LOCOMOTION_MODES),
        "target:switch",
        "target:clear",
        "target:assist",
        "target:entity",
        "target:choice_multi",
        "auto_attack:AttackOn",
        "auto_attack:AttackOff",
        *(f"ability:{name}" for name in ABILITY_SLOTS),
        "posture:Stand",
        "posture:Sit",
    ]
    totals: dict[str, dict[str, int]] = {
        k: {"support": 0, "predicted": 0, "tp": 0, "fp": 0, "valid": 0} for k in action_keys
    }

    def _add(
        key: str,
        valid_m: np.ndarray,
        labels_arr: np.ndarray,
        preds_arr: np.ndarray,
        pos_cond: np.ndarray,
        pred_cond: np.ndarray,
        *,
        exact_match: bool = False,
    ) -> None:
        sup = valid_m & pos_cond
        prd = valid_m & pred_cond
        tp_m = (sup & prd & (preds_arr == labels_arr)) if exact_match else (sup & prd)
        fp_m = prd & (~tp_m)
        dst = totals[key]
        dst["support"] += int(sup.sum())
        dst["predicted"] += int(prd.sum())
        dst["tp"] += int(tp_m.sum())
        dst["fp"] += int(fp_m.sum())
        dst["valid"] += int(valid_m.sum())

    for ep, pred in zip(episodes, ep_preds, strict=True):
        if ep.length == 0:
            continue
        for idx, name in enumerate(LOCOMOTION_MODES):
            _add(
                f"loco:{name}",
                pred.mode_valid,
                ep.locomotion_mode,
                pred.mode_pred,
                ep.locomotion_mode == idx,
                pred.mode_pred == idx,
            )
        _add(
            "target:switch",
            pred.ptr_valid,
            ep.target_ptr,
            pred.ptr_pred,
            ep.target_ptr > 0,
            pred.ptr_pred > 0,
            exact_match=True,
        )
        _add(
            "target:clear",
            pred.ptr_valid,
            ep.target_ptr,
            pred.ptr_pred,
            ep.target_ptr == TARGET_PTR_CLEAR,
            pred.ptr_pred == TARGET_PTR_CLEAR,
        )
        _add(
            "target:assist",
            pred.ptr_valid,
            ep.target_ptr,
            pred.ptr_pred,
            (ep.target_ptr >= TARGET_PTR_ASSIST_OFFSET)
            & (ep.target_ptr < TARGET_PTR_ENTITY_OFFSET),
            (pred.ptr_pred >= TARGET_PTR_ASSIST_OFFSET)
            & (pred.ptr_pred < TARGET_PTR_ENTITY_OFFSET),
            exact_match=True,
        )
        _add(
            "target:entity",
            pred.ptr_valid,
            ep.target_ptr,
            pred.ptr_pred,
            ep.target_ptr >= TARGET_PTR_ENTITY_OFFSET,
            pred.ptr_pred >= TARGET_PTR_ENTITY_OFFSET,
            exact_match=True,
        )
        multi_mask = (
            ep.multi_target_choice
            if ep.multi_target_choice is not None
            else np.zeros(ep.length, dtype=np.bool_)
        )
        _add(
            "target:choice_multi",
            pred.ptr_valid & multi_mask,
            ep.target_ptr,
            pred.ptr_pred,
            ep.target_ptr > 0,
            pred.ptr_pred > 0,
            exact_match=True,
        )
        _add(
            "auto_attack:AttackOn",
            pred.atk_valid,
            ep.auto_attack,
            pred.atk_pred,
            ep.auto_attack == 1,
            pred.atk_pred == 1,
        )
        _add(
            "auto_attack:AttackOff",
            pred.atk_valid,
            ep.auto_attack,
            pred.atk_pred,
            ep.auto_attack == 2,
            pred.atk_pred == 2,
        )
        for idx, name in enumerate(ABILITY_SLOTS, start=1):
            _add(
                f"ability:{name}",
                pred.ab_valid,
                ep.ability,
                pred.ab_pred,
                ep.ability == idx,
                pred.ab_pred == idx,
            )
        _add(
            "posture:Stand",
            pred.pos_valid,
            ep.posture,
            pred.pos_pred,
            ep.posture == 1,
            pred.pos_pred == 1,
        )
        _add(
            "posture:Sit",
            pred.pos_valid,
            ep.posture,
            pred.pos_pred,
            ep.posture == 2,
            pred.pos_pred == 2,
        )

    out: dict[str, ActionClassMetrics] = {}
    for k, c in totals.items():
        sup = c["support"]
        prd = c["predicted"]
        tp = c["tp"]
        fp = c["fp"]
        neg = c["valid"] - sup
        out[k] = ActionClassMetrics(
            support=sup,
            predicted=prd,
            true_positives=tp,
            false_positives=fp,
            recall=(tp / sup if sup > 0 else None),
            precision=(tp / prd if prd > 0 else None),
            fp_rate=(fp / neg if neg > 0 else 0.0),
        )
    return out


def match_events_within_tolerance(
    gt_ticks: Sequence[int],
    pred_ticks: Sequence[int],
    *,
    tolerance_ticks: int = DEFAULT_EVENT_TOLERANCE_TICKS,
) -> int:
    """Maximum-cardinality 1-to-1 matching between sorted event ticks within `±tolerance_ticks`.

    Each ground-truth event may match at most one predicted event, and each predicted event
    may match at most one ground-truth event (greedy earliest-deadline two-pointer matching).
    """
    if tolerance_ticks < 0:
        raise ValueError(f"tolerance_ticks must be non-negative, got {tolerance_ticks}")
    gt = sorted(gt_ticks)
    pr = sorted(pred_ticks)
    i = 0
    j = 0
    matched = 0
    while i < len(gt) and j < len(pr):
        diff = pr[j] - gt[i]
        if diff < -tolerance_ticks:
            j += 1
        elif diff > tolerance_ticks:
            i += 1
        else:
            matched += 1
            i += 1
            j += 1
    return matched


def _ptr_identity_at(ep: PreparedEpisode, t: int, ptr_idx: int) -> tuple[int, int, int]:
    """Return `(kind, spawn_id, revision)` for `ptr_idx` at tick `t` (fallback to index)."""
    if ep.target_ptr_identity is not None and 0 <= ptr_idx < ep.target_ptr_identity.shape[1]:
        row = ep.target_ptr_identity[t, ptr_idx]
        return (int(row[0]), int(row[1]), int(row[2]))
    if ptr_idx == 0:
        return (0, 0, 0)
    if ptr_idx == TARGET_PTR_CLEAR:
        return (1, 0, 0)
    if TARGET_PTR_ASSIST_OFFSET <= ptr_idx < TARGET_PTR_ENTITY_OFFSET:
        return (2, ptr_idx, 0)
    return (3, ptr_idx, 0)


def compute_tolerant_action_metrics(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
    *,
    tolerance_ticks: int = DEFAULT_EVENT_TOLERANCE_TICKS,
) -> dict[str, ActionClassMetrics]:
    """Compute ±`tolerance_ticks` 1-to-1 matched metrics for rare single actions.

    Covers target changes (`target:switch`, `target:clear`, `target:assist`, `target:entity`),
    `auto_attack:AttackOn`/`AttackOff`, all 12 `ability:<name>` slots, and `posture:Stand`/`Sit`.
    Target changes require matching creature/member identity `(kind, spawn_id, revision)` rather
    than list slot index. Matching never crosses episode boundaries, exclusion gaps (each
    `PreparedEpisode` is a single contiguous segment), or internal `recurrent_reset` ticks.
    """
    if len(episodes) != len(ep_preds):
        raise ValueError("episodes and ep_preds must have identical lengths")

    action_keys: list[str] = [
        "target:switch",
        "target:clear",
        "target:assist",
        "target:entity",
        "target:choice_multi",
        "auto_attack:AttackOn",
        "auto_attack:AttackOff",
        *(f"ability:{name}" for name in ABILITY_SLOTS),
        "posture:Stand",
        "posture:Sit",
    ]
    totals: dict[str, dict[str, int]] = {
        k: {"support": 0, "predicted": 0, "tp": 0, "valid": 0} for k in action_keys
    }

    for ep, pred in zip(episodes, ep_preds, strict=True):
        if ep.length == 0:
            continue
        # Split at any internal recurrent_reset (t > 0) so matching never crosses a reset.
        boundaries = [0]
        for t in range(1, ep.length):
            if bool(ep.recurrent_reset[t]):
                boundaries.append(t)
        boundaries.append(ep.length)

        for seg_start, seg_end in zip(boundaries, boundaries[1:], strict=False):
            # Per-identity tick lists for target changes (all & multi-candidate subset)
            gt_ptr_by_id: dict[tuple[int, int, int], list[int]] = defaultdict(list)
            pr_ptr_by_id: dict[tuple[int, int, int], list[int]] = defaultdict(list)
            gt_multi_by_id: dict[tuple[int, int, int], list[int]] = defaultdict(list)
            pr_multi_by_id: dict[tuple[int, int, int], list[int]] = defaultdict(list)
            gt_simple: dict[str, list[int]] = defaultdict(list)
            pr_simple: dict[str, list[int]] = defaultdict(list)

            ptr_v_cnt = 0
            ptr_multi_v_cnt = 0
            atk_v_cnt = 0
            ab_v_cnt = 0
            pos_v_cnt = 0

            for t in range(seg_start, seg_end):
                if pred.ptr_valid[t]:
                    ptr_v_cnt += 1
                    g_ptr = int(ep.target_ptr[t])
                    p_ptr = int(pred.ptr_pred[t])
                    is_multi = ep.multi_target_choice is not None and bool(
                        ep.multi_target_choice[t]
                    )
                    if is_multi:
                        ptr_multi_v_cnt += 1
                    if g_ptr > 0:
                        g_ident = _ptr_identity_at(ep, t, g_ptr)
                        gt_ptr_by_id[g_ident].append(t)
                        if is_multi:
                            gt_multi_by_id[g_ident].append(t)
                    if p_ptr > 0:
                        p_ident = _ptr_identity_at(ep, t, p_ptr)
                        pr_ptr_by_id[p_ident].append(t)
                        if is_multi:
                            pr_multi_by_id[p_ident].append(t)

                if pred.atk_valid[t]:
                    atk_v_cnt += 1
                    g_atk = int(ep.auto_attack[t])
                    p_atk = int(pred.atk_pred[t])
                    if g_atk == 1:
                        gt_simple["auto_attack:AttackOn"].append(t)
                    elif g_atk == 2:
                        gt_simple["auto_attack:AttackOff"].append(t)
                    if p_atk == 1:
                        pr_simple["auto_attack:AttackOn"].append(t)
                    elif p_atk == 2:
                        pr_simple["auto_attack:AttackOff"].append(t)

                if pred.ab_valid[t]:
                    ab_v_cnt += 1
                    g_ab = int(ep.ability[t])
                    p_ab = int(pred.ab_pred[t])
                    if 1 <= g_ab <= len(ABILITY_SLOTS):
                        gt_simple[f"ability:{ABILITY_SLOTS[g_ab - 1]}"].append(t)
                    if 1 <= p_ab <= len(ABILITY_SLOTS):
                        pr_simple[f"ability:{ABILITY_SLOTS[p_ab - 1]}"].append(t)

                if pred.pos_valid[t]:
                    pos_v_cnt += 1
                    g_pos = int(ep.posture[t])
                    p_pos = int(pred.pos_pred[t])
                    if g_pos == 1:
                        gt_simple["posture:Stand"].append(t)
                    elif g_pos == 2:
                        gt_simple["posture:Sit"].append(t)
                    if p_pos == 1:
                        pr_simple["posture:Stand"].append(t)
                    elif p_pos == 2:
                        pr_simple["posture:Sit"].append(t)

            # Accumulate valid step counts per head
            for k in ("target:switch", "target:clear", "target:assist", "target:entity"):
                totals[k]["valid"] += ptr_v_cnt
            totals["target:choice_multi"]["valid"] += ptr_multi_v_cnt
            for k in ("auto_attack:AttackOn", "auto_attack:AttackOff"):
                totals[k]["valid"] += atk_v_cnt
            for name in ABILITY_SLOTS:
                totals[f"ability:{name}"]["valid"] += ab_v_cnt
            for k in ("posture:Stand", "posture:Sit"):
                totals[k]["valid"] += pos_v_cnt

            # Target changes: 1-to-1 match per exact creature/member identity
            all_ids = set(gt_ptr_by_id.keys()) | set(pr_ptr_by_id.keys())
            kind_to_key = {1: "target:clear", 2: "target:assist", 3: "target:entity"}
            for ident in all_ids:
                g_list = gt_ptr_by_id.get(ident, ())
                p_list = pr_ptr_by_id.get(ident, ())
                tp = match_events_within_tolerance(g_list, p_list, tolerance_ticks=tolerance_ticks)
                totals["target:switch"]["support"] += len(g_list)
                totals["target:switch"]["predicted"] += len(p_list)
                totals["target:switch"]["tp"] += tp
                sub_key = kind_to_key.get(ident[0])
                if sub_key is not None:
                    totals[sub_key]["support"] += len(g_list)
                    totals[sub_key]["predicted"] += len(p_list)
                    totals[sub_key]["tp"] += tp

            # Multi-candidate (>= 2 permitted opponents) target choices: per-identity 1-to-1 match
            for ident in set(gt_multi_by_id.keys()) | set(pr_multi_by_id.keys()):
                g_list = gt_multi_by_id.get(ident, ())
                p_list = pr_multi_by_id.get(ident, ())
                tp = match_events_within_tolerance(g_list, p_list, tolerance_ticks=tolerance_ticks)
                totals["target:choice_multi"]["support"] += len(g_list)
                totals["target:choice_multi"]["predicted"] += len(p_list)
                totals["target:choice_multi"]["tp"] += tp

            # Non-target rare single actions: 1-to-1 match per action key
            for k in action_keys:
                if k.startswith("target:"):
                    continue
                g_list = gt_simple.get(k, ())
                p_list = pr_simple.get(k, ())
                if not g_list and not p_list:
                    continue
                tp = match_events_within_tolerance(g_list, p_list, tolerance_ticks=tolerance_ticks)
                totals[k]["support"] += len(g_list)
                totals[k]["predicted"] += len(p_list)
                totals[k]["tp"] += tp

    out: dict[str, ActionClassMetrics] = {}
    for k, c in totals.items():
        sup = c["support"]
        prd = c["predicted"]
        tp = c["tp"]
        fp = prd - tp
        neg = c["valid"] - sup
        out[k] = ActionClassMetrics(
            support=sup,
            predicted=prd,
            true_positives=tp,
            false_positives=fp,
            recall=(tp / sup if sup > 0 else None),
            precision=(tp / prd if prd > 0 else None),
            fp_rate=(fp / neg if neg > 0 else 0.0),
        )
    return out


def summarize_dataset_action_counts(
    episodes: Sequence[PreparedEpisode],
) -> dict[str, dict[str, int]]:
    """Return exact ground-truth label frequency counts per discrete head over supervised steps."""
    loco_counts = {name: 0 for name in LOCOMOTION_MODES}
    atk_names = ("NoOp", "AttackOn", "AttackOff")
    atk_counts = dict.fromkeys(atk_names, 0)
    ab_names = ("NoOp", *ABILITY_SLOTS)
    ab_counts = dict.fromkeys(ab_names, 0)
    pos_names = ("NoOp", "Stand", "Sit")
    pos_counts = dict.fromkeys(pos_names, 0)
    ptr_counts = {"NoOp": 0, "Clear": 0, "Assist": 0, "Entity": 0}

    for ep in episodes:
        sup = ep.sample_weight > 0.0
        if not np.any(sup):
            continue
        for k, v in zip(*np.unique(ep.locomotion_mode[sup], return_counts=True), strict=True):
            loco_counts[LOCOMOTION_MODES[int(k)]] += int(v)
        for k, v in zip(*np.unique(ep.auto_attack[sup], return_counts=True), strict=True):
            atk_counts[atk_names[int(k)]] += int(v)
        for k, v in zip(*np.unique(ep.ability[sup], return_counts=True), strict=True):
            ab_counts[ab_names[int(k)]] += int(v)
        for k, v in zip(*np.unique(ep.posture[sup], return_counts=True), strict=True):
            pos_counts[pos_names[int(k)]] += int(v)
        for k, v in zip(*np.unique(ep.target_ptr[sup], return_counts=True), strict=True):
            idx = int(k)
            cnt = int(v)
            if idx == 0:
                ptr_counts["NoOp"] += cnt
            elif idx == TARGET_PTR_CLEAR:
                ptr_counts["Clear"] += cnt
            elif TARGET_PTR_ASSIST_OFFSET <= idx < TARGET_PTR_ENTITY_OFFSET:
                ptr_counts["Assist"] += cnt
            else:
                ptr_counts["Entity"] += cnt

    return {
        "locomotion_mode": loco_counts,
        "target_ptr": ptr_counts,
        "auto_attack": atk_counts,
        "ability": ab_counts,
        "posture": pos_counts,
    }


def _process_peak_rss_mb() -> float | None:
    """Return peak process resident memory in MiB (Windows `GetProcessMemoryInfo` or POSIX)."""
    if sys.platform == "win32":
        try:

            class _ProcessMemoryCounters(ctypes.Structure):
                _fields_ = [
                    ("cb", ctypes.c_ulong),
                    ("PageFaultCount", ctypes.c_ulong),
                    ("PeakWorkingSetSize", ctypes.c_size_t),
                    ("WorkingSetSize", ctypes.c_size_t),
                    ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                    ("PagefileUsage", ctypes.c_size_t),
                    ("PeakPagefileUsage", ctypes.c_size_t),
                ]

            counters = _ProcessMemoryCounters()
            counters.cb = ctypes.sizeof(counters)
            get_proc = ctypes.windll.kernel32.GetCurrentProcess
            get_proc.restype = ctypes.c_void_p
            get_mem = ctypes.windll.psapi.GetProcessMemoryInfo
            get_mem.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_ulong]
            get_mem.restype = ctypes.c_int
            handle = get_proc()
            ok = get_mem(handle, ctypes.byref(counters), counters.cb)
            if ok:
                return round(counters.PeakWorkingSetSize / (1024.0 * 1024.0), 2)
        except Exception:
            return None
        return None
    try:
        import resource

        rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
        divisor = (1024.0 * 1024.0) if sys.platform == "darwin" else 1024.0
        return round(rss / divisor, 2)
    except Exception:
        return None


def resolve_dataset_paths(paths: Sequence[Path | str]) -> list[Path]:
    resolved: list[Path] = []
    for p in paths:
        path = Path(p)
        if path.is_dir():
            resolved.extend(sorted(path.rglob("*.eqtraj")))
        elif path.is_file():
            resolved.append(path)
        else:
            raise FileNotFoundError(f"Trajectory path does not exist: {path}")
    return resolved


def _tank_targets_by_frame(
    frames: Sequence[TrajectoryFrame], gap_offsets: tuple[int, ...]
) -> list[int | None]:
    """Only pair helpers and tanks within the same uninterrupted part of the file."""
    clock = _recording_clock_ms(frames)
    targets: list[int | None] = []
    start = 0
    for end in (*gap_offsets, len(frames)):
        local_clock = {i - start: clock[i] for i in range(start, end)}
        times, spawns = build_tank_target_timeline(frames[start:end], local_clock)
        targets.extend(
            lookup_tank_target_spawn_id(times, spawns, ms) for ms in local_clock.values()
        )
        start = end
    return targets


def _recording_run_label(path: Path) -> str:
    """Return a short run label (e.g. 'T1108' for '.../T1108/out/run.eqtraj')."""
    if path.name == "run.eqtraj":
        if path.parent.name == "out" and path.parent.parent.name:
            return path.parent.parent.name
        if path.parent.name:
            return path.parent.name
    return path.stem or path.name


def build_file_featurized_observations(
    frames: Sequence[TrajectoryFrame],
    gap_offsets: tuple[int, ...] = (),
    featurizer_config: FeaturizerConfig = DEFAULT_FEATURIZER_CONFIG,
) -> list[FeaturizedObservation]:
    """Featurize every frame of a recording in live-equivalent chronological order.

    Mirrors `PolicyServerEngine.step_batch` tick-for-tick: one `EventRingAccumulator` per
    `agent_id`, persisting combat recency across goal changes (`episode_reset`) and exclusion
    cuts, and resetting only on run/session start, recording gaps, zoning, or character death.
    """
    out: list[FeaturizedObservation] = []
    start = 0
    for end in (*gap_offsets, len(frames)):
        after_gap = start > 0
        # agent_id -> (ring, last_session_id, last_control_epoch, last_obs)
        by_agent: dict[int, tuple[EventRingAccumulator, int, int, Any]] = {}
        for frame in frames[start:end]:
            aid = int(frame.agent_id)
            st = by_agent.get(aid)
            if st is None:
                ring = EventRingAccumulator(config=featurizer_config)
                reset_memory = True
            else:
                ring, last_sess, last_epoch, last_obs = st
                same_session = int(frame.session_id) == last_sess
                epoch_rose = same_session and int(frame.control_epoch) > last_epoch
                reset_memory = should_reset_combat_memory(
                    last_obs,
                    frame.obs,
                    same_session=same_session,
                    episode_reset=frame.episode_reset,
                    recurrent_reset=bool(frame.recurrent_reset or epoch_rose),
                    follows_gap=False,
                )
            if after_gap and st is None:
                reset_memory = True
            feat = featurize_observation(
                frame.obs,
                event_ring=ring,
                reset_event_ring=reset_memory,
                config=featurizer_config,
            )
            if any(ev.kind == "SelfDied" for ev in frame.obs.events):
                ring.reset()
            by_agent[aid] = (ring, int(frame.session_id), int(frame.control_epoch), frame.obs)
            out.append(feat)
        start = end
    return out


def compute_rare_window_weights(
    episodes: Sequence[PreparedEpisode],
    windows: Sequence[tuple[int, int]],
    *,
    train_len: int,
    rare_weight: float,
) -> list[float]:
    """Return per-window training weights in `[1.0, 5.0]` chosen strictly by combat situation.

    A training window receives `rare_weight` (capped at `<= 5.0`) if its supervised suffix
    contains any valid, non-excluded tick with:
      1. `auto_attack == AttackOff` (label 2), OR
      2. a MainTank entity `target_ptr` switch (`ptr >= TARGET_PTR_ENTITY_OFFSET` and not
         `target_loss_suppressed`), OR
      3. a segment-start / goal-change (`t <= 1`) `auto_attack != NoOp`.
    """
    if rare_weight <= 1.0:
        return [1.0] * len(windows)
    capped = min(5.0, float(rare_weight))
    weights: list[float] = []
    for ep_idx, sup_start in windows:
        ep = episodes[ep_idx]
        sup_end = min(ep.length, sup_start + train_len)
        sl = slice(sup_start, sup_end)
        valid = (ep.sample_weight[sl] > 0.0) & (~ep.dead_or_unconscious[sl]) & (~ep.wrong_place[sl])
        if not bool(valid.any()):
            weights.append(1.0)
            continue
        has_atk_off = bool((valid & (ep.auto_attack[sl] == 2)).any())
        is_tank_sw = (
            valid
            & (ep.target_role_code[sl] == ROLE_CODE_MAIN_TANK)
            & (ep.target_ptr[sl] >= TARGET_PTR_ENTITY_OFFSET)
        )
        if ep.target_loss_suppressed is not None:
            is_tank_sw = is_tank_sw & (~ep.target_loss_suppressed[sl])
        has_tank_switch = bool(is_tank_sw.any())
        has_start_atk = False
        if sup_start <= 1:
            end_start = min(sup_end, 2)
            for t_i in range(sup_start, end_start):
                if (
                    ep.sample_weight[t_i] > 0.0
                    and not ep.dead_or_unconscious[t_i]
                    and not ep.wrong_place[t_i]
                    and ep.auto_attack[t_i] != 0
                ):
                    has_start_atk = True
                    break
        weights.append(capped if (has_atk_off or has_tank_switch or has_start_atk) else 1.0)
    return weights


@dataclass(slots=True)
class _LoadedSegmentEntry:
    seg: EpisodeSegment
    is_group: bool
    split_unit: tuple[Any, ...]
    obs_rev: int | None
    tank_spawn_ids: tuple[int | None, ...] | None
    tie_ver: int | None
    focus_snaps: tuple[TankFocus, ...] | None
    post_death: tuple[bool, ...]
    dead_or_unconscious: tuple[bool, ...]
    wrong_place: tuple[bool, ...]
    recording_name: str
    recording_deaths: int
    feats: tuple[FeaturizedObservation, ...]


def load_episodes_from_paths(
    paths: Sequence[Path | str],
    cfg: BCTrainConfig,
    *,
    featurizer_config: FeaturizerConfig = DEFAULT_FEATURIZER_CONFIG,
) -> list[PreparedEpisode]:
    """Load all `.eqtraj` files (accepting files or directories) and prepare complete episodes.

    Enforces:
    - Privacy checks on headers (`debug_text_included=False`) and every parsed frame.
    - Verified report gaps cut every slot. Reject inconsistent gap data. For older
      files with unexplained loss or an incomplete close, drop the last episode
      of each session and warn.
    - Pause filtering: `Human` frames are excluded on `Headless` hosts and in any
      session that also contains `Heuristic` or `Model` frames (where `Human` ticks
      precede `arm()`). Recording-only `Graphical` `Human` sessions are kept.
    """
    resolved = resolve_dataset_paths(paths)
    manifest: SplitManifest | None = None
    select_by_file: dict[int, list[Any]] = {}
    test_by_file: dict[int, list[Any]] = {}
    if cfg.split_file is not None:
        manifest = read_split_manifest(cfg.split_file)
        if not manifest.select:
            raise ValueError(
                f"Split manifest {cfg.split_file} must define at least one 'select' stretch "
                "for epoch selection"
            )
        select_by_file, test_by_file = resolve_split_manifest_recordings(manifest, resolved)

    all_entries: list[_LoadedSegmentEntry] = []
    seen_episode_keys: set[EpisodeKey] = set()
    disallowed_human_sessions: set[SessionKey] = set()
    seen_file_revisions: set[int] = set()
    group_file_revisions: set[int] = set()
    seen_run_labels: dict[str, int] = {}

    for file_idx, file_path in enumerate(resolved):
        base_label = _recording_run_label(file_path)
        label_count = seen_run_labels.get(base_label, 0) + 1
        seen_run_labels[base_label] = label_count
        file_label = base_label if label_count == 1 else f"{base_label}#{label_count}"
        # Reject debug_text_included headers before decompressing or loading frames.
        with file_path.open("rb") as stream:
            header = read_eqtraj_header(stream)
            validate_training_header(header, source=file_path.name)
        res = read_eqtraj_checked(file_path)
        for frame in res.frames:
            validate_frame_privacy(frame, source=file_path.name)

        # Evaluate pause eligibility across all parsed frames of each session in this file
        # before dropping an incomplete tail episode, so a truncated armed episode still
        # identifies pre-arm paused Human frames in earlier episodes of the same session.
        for frame in res.frames:
            skey: SessionKey = (frame.agent_id, frame.session_id)
            if header.host_kind == "Headless" or frame.source.kind in ("Heuristic", "Model"):
                disallowed_human_sessions.add(skey)

        integrity = check_recording_integrity(file_path, res)
        gap_offsets = integrity.gap_offsets
        file_obs_rev = None if integrity.report is None else integrity.report.observation_revision
        file_tie_ver = (
            None if integrity.report is None else integrity.report.target_tie_rule_version
        )
        resolved_tie_ver = validate_target_tie_rule_version(file_tie_ver, source=file_path.name)
        if not cfg.allow_legacy_recordings:
            validate_recording_observation_revision(
                integrity,
                frames=res.frames,
                mask_stuck=featurizer_config.mask_stuck,
                source=file_path.name,
            )
        if file_obs_rev is not None:
            seen_file_revisions.add(file_obs_rev)

        dropped_set: set[EpisodeKey] = set()
        if not integrity.clean:
            kept_after_drop, dropped = drop_last_episode_per_session(res.frames)
            dropped_set = set(dropped)
            LOGGER.warning(
                "Incomplete recording %s (%s); kept %d frames, dropped last episode per session: "
                "%s",
                file_path.name,
                integrity.reason,
                len(kept_after_drop),
                dropped,
            )

        exclusions = read_recording_exclusions(file_path)
        applied = apply_recording_exclusions(
            res.frames,
            exclusions,
            source=file_path.name,
            require_contiguous_ticks=True,
            dropped_episodes=dropped_set,
            gap_offsets=gap_offsets,
        )
        if exclusions is not None and applied.excluded_frame_count > 0:
            LOGGER.info(
                "Applied %d exclusion rule(s) to %s: excluded %d frame(s), kept %d frame(s) "
                "across %d episode segment(s)",
                len(applied.excluded_by_rule),
                file_path.name,
                applied.excluded_frame_count,
                applied.kept_frame_count,
                len(applied.segments),
            )
            for rule, count in applied.excluded_by_rule:
                LOGGER.info(
                    "Excluded %d frame(s) from %s slot %d (frames=%s..%s, ticks=%s..%s, reason=%r)",
                    count,
                    file_path.name,
                    rule.slot,
                    rule.from_frame,
                    rule.to_frame,
                    rule.from_tick,
                    rule.to_tick,
                    rule.reason,
                )

        kept_frames = [f for seg in applied.segments for f in seg.frames]
        kept_indices = [i for seg in applied.segments for i in seg.frame_indices]

        vel_sanity = check_recording_velocity_sanity(kept_frames, source=file_path.name)
        for warning_msg in vel_sanity.warnings:
            LOGGER.warning("%s", warning_msg)

        self_vel_report = check_recording_self_velocity_consistency(
            kept_frames, source=file_path.name, frame_indices=kept_indices, gap_offsets=gap_offsets
        )
        for warning_msg in self_vel_report.warnings:
            LOGGER.warning("%s", warning_msg)

        stuck_report = check_recording_stuck_safety(
            kept_frames, source=file_path.name, frame_indices=kept_indices, gap_offsets=gap_offsets
        )
        for slot_stat in stuck_report.slots:
            LOGGER.info(
                "Recording %s slot %d: %.1fs total, stuck=%.1fs (max_run=%.1fs), "
                "still_with_target=%.1fs (out_of_melee=%.1fs, max_oor_run=%.1fs)",
                file_path.name,
                slot_stat.slot,
                slot_stat.total_sec,
                slot_stat.stuck_sec,
                slot_stat.max_stuck_run_sec,
                slot_stat.still_with_target_sec,
                slot_stat.still_with_target_out_of_melee_sec,
                slot_stat.max_still_out_of_melee_run_sec,
            )
        for warning_msg in stuck_report.warnings:
            LOGGER.warning("%s", warning_msg)

        file_keys: set[EpisodeKey] = set()
        for seg in applied.segments:
            if seg.key in seen_episode_keys:
                raise ValueError(
                    f"Duplicate episode {seg.key} across multiple files "
                    "(check for merged files with a colliding session_id)"
                )
            file_keys.add(seg.key)
        seen_episode_keys.update(file_keys)

        file_is_group = recording_has_group(res.frames)
        if file_is_group and file_obs_rev is not None:
            group_file_revisions.add(file_obs_rev)
        tank_targets = _tank_targets_by_frame(res.frames, gap_offsets) if file_is_group else []
        tank_focus_snaps = (
            build_tank_focus_snapshots(res.frames, gap_offsets) if resolved_tie_ver >= 2 else []
        )
        file_feats = build_file_featurized_observations(res.frames, gap_offsets, featurizer_config)
        post_death_flags = compute_post_death_return_flags(res.frames, gap_offsets)
        dead_unconscious_flags = compute_dead_or_unconscious_flags(res.frames)
        wrong_place_flags = (
            compute_wrong_place_flags(res.frames, gap_offsets)
            if file_is_group
            else [False] * len(res.frames)
        )
        file_deaths = count_recording_deaths(res.frames)

        def _seg_tank_targets(
            seg: EpisodeSegment,
            t_targets: list[int | None] = tank_targets,
        ) -> tuple[int | None, ...] | None:
            if not t_targets:
                return None
            return tuple(t_targets[i] for i in seg.frame_indices)

        def _seg_tank_focus(
            seg: EpisodeSegment,
            t_focus: list[TankFocus] = tank_focus_snaps,
        ) -> tuple[TankFocus, ...] | None:
            if not t_focus:
                return None
            return tuple(t_focus[i] for i in seg.frame_indices)

        def _seg_feats(
            seg: EpisodeSegment,
            f_all: list[FeaturizedObservation] = file_feats,
        ) -> tuple[FeaturizedObservation, ...]:
            return tuple(f_all[i] for i in seg.frame_indices)

        def _seg_flags(
            seg: EpisodeSegment,
            flags: list[bool],
        ) -> tuple[bool, ...]:
            return tuple(flags[i] for i in seg.frame_indices)

        def _entry(
            seg: EpisodeSegment,
            is_grp: bool,
            unit: tuple[Any, ...],
            *,
            obs_rev: int | None = file_obs_rev,
            tie_ver: int | None = file_tie_ver,
            pd_flags: list[bool] = post_death_flags,
            du_flags: list[bool] = dead_unconscious_flags,
            wp_flags: list[bool] = wrong_place_flags,
            r_name: str = file_label,
            r_deaths: int = file_deaths,
        ) -> _LoadedSegmentEntry:
            return _LoadedSegmentEntry(
                seg=seg,
                is_group=is_grp,
                split_unit=unit,
                obs_rev=obs_rev,
                tank_spawn_ids=_seg_tank_targets(seg),
                tie_ver=tie_ver,
                focus_snaps=_seg_tank_focus(seg),
                post_death=_seg_flags(seg, pd_flags),
                dead_or_unconscious=_seg_flags(seg, du_flags),
                wrong_place=_seg_flags(seg, wp_flags),
                recording_name=r_name,
                recording_deaths=r_deaths,
                feats=_seg_feats(seg),
            )

        if manifest is not None:
            tr_segs, sel_segs, tst_segs = partition_segments_by_split_stretches(
                applied.segments,
                frames=res.frames,
                select_stretches=select_by_file.get(file_idx, ()),
                test_stretches=test_by_file.get(file_idx, ()),
                source=str(file_path),
            )
            for role, role_segs in (("train", tr_segs), ("select", sel_segs), ("test", tst_segs)):
                for seg in role_segs:
                    all_entries.append(_entry(seg, file_is_group, ("fixed_split", role, file_idx)))
        elif file_is_group and cfg.group_split_mode == "stretch":
            stretch_ms = max(1, int(round(cfg.group_stretch_sec * 1000.0)))
            for sub_seg, bucket in split_segments_by_time_stretch(
                applied.segments, stretch_ms=stretch_ms
            ):
                all_entries.append(_entry(sub_seg, True, ("group_stretch", file_idx, bucket)))
        elif file_is_group and cfg.group_split_mode == "file":
            for seg in applied.segments:
                all_entries.append(_entry(seg, True, ("group_file", file_idx)))
        else:
            for seg in applied.segments:
                all_entries.append(
                    _entry(seg, file_is_group, ("episode", seg.key[0], seg.key[1], seg.key[2]))
                )

    # Mixing revision 4 and revision 5 in one training dataset is allowed because the v1 wire
    # format and per-tick `goal_authorized` feature are identical (so existing rev-4 recordings
    # stay reusable), but warn explicitly because rev-5 group recordings also reflect group mana
    # chat pull holds whereas rev-4 group recordings do not.
    if 4 in seen_file_revisions and 5 in seen_file_revisions:
        LOGGER.warning(
            "Mixed observation revisions 4 and 5 in training dataset (all_revisions=%s, "
            "group_revisions=%s): allowed because frame layout and per-tick goal_authorized "
            "inputs match, but revision 5 group recordings also reflect group mana chat pull "
            "holds whereas revision 4 group recordings do not.",
            sorted(seen_file_revisions),
            sorted(group_file_revisions),
        )

    all_entries.sort(key=lambda item: (item.seg.key, item.seg.segment_index))
    prepared: list[PreparedEpisode] = []
    for entry in all_entries:
        seg = entry.seg
        skey = (seg.key[0], seg.key[1])
        allow_human = skey not in disallowed_human_sessions
        # Omit episodes made exclusively of excluded pre-arm/headless Human frames so they
        # cannot consume train/val split slots with zero supervised steps.
        if not allow_human and all(f.source.kind == "Human" for f in seg.frames):
            continue
        prepared.append(
            prepare_episode(
                seg.key,
                seg.frames,
                cfg,
                featurizer_config=featurizer_config,
                allow_human=allow_human,
                segment_index=seg.segment_index,
                truncated=seg.truncated,
                terminated=seg.terminated,
                cut_by_exclusion=seg.cut_by_exclusion,
                cut_by_gap=seg.cut_by_gap,
                started_after_cut=seg.started_after_cut,
                is_group=entry.is_group,
                split_unit=entry.split_unit,
                observation_revision=entry.obs_rev,
                tank_target_spawn_ids=entry.tank_spawn_ids,
                target_tie_rule_version=entry.tie_ver,
                tank_focus_states=entry.focus_snaps,
                post_death_return_flags=entry.post_death,
                dead_or_unconscious_flags=entry.dead_or_unconscious,
                wrong_place_flags=entry.wrong_place,
                recording_name=entry.recording_name,
                recording_deaths=entry.recording_deaths,
                precomputed_feats=entry.feats,
            )
        )
    return prepared


def split_prepared_episodes(
    episodes: Sequence[PreparedEpisode],
    *,
    val_fraction: float,
    seed: int,
    group_split_mode: str = "episode",
) -> tuple[list[PreparedEpisode], list[PreparedEpisode]]:
    """Split prepared episodes into `(train_eps, val_eps)` respecting `group_split_mode`.

    - `"episode"`: splits every `EpisodeKey` independently (identical to `split_episodes_by_id`).
    - `"stretch"` / `"file"`: splits solo episodes by `EpisodeKey` and group episodes by their
      shared `split_unit` (either synchronized `(file_idx, stretch_bucket)` across all party
      members or whole `(file_idx,)`), keeping all groupmates of a held-out unit together.
    """
    if group_split_mode not in GROUP_SPLIT_MODES:
        raise ValueError(
            f"group_split_mode must be one of {GROUP_SPLIT_MODES}, got {group_split_mode!r}"
        )
    if group_split_mode == "episode":
        by_key: dict[EpisodeKey, list[PreparedEpisode]] = defaultdict(list)
        for ep in episodes:
            by_key[ep.key].append(ep)
        train_keys, val_keys = split_episodes_by_id(
            {k: [] for k in by_key}, val_fraction=val_fraction, seed=seed
        )
        return (
            [ep for k in train_keys for ep in by_key[k]],
            [ep for k in val_keys for ep in by_key[k]],
        )

    def _split_unit_map(
        unit_map: dict[tuple[Any, ...], list[PreparedEpisode]],
    ) -> tuple[list[PreparedEpisode], list[PreparedEpisode]]:
        keys = sorted(unit_map.keys())
        if not keys or val_fraction == 0.0 or len(keys) == 1:
            return ([ep for k in keys for ep in unit_map[k]], [])
        rng = random.Random(seed)
        shuffled = list(keys)
        rng.shuffle(shuffled)
        n_val = max(1, min(len(shuffled) - 1, round(len(shuffled) * val_fraction)))
        v_keys = sorted(shuffled[:n_val])
        t_keys = sorted(shuffled[n_val:])
        return (
            [ep for k in t_keys for ep in unit_map[k]],
            [ep for k in v_keys for ep in unit_map[k]],
        )

    solo_units: dict[tuple[Any, ...], list[PreparedEpisode]] = defaultdict(list)
    group_units: dict[tuple[Any, ...], list[PreparedEpisode]] = defaultdict(list)
    for ep in episodes:
        unit = ep.split_unit if ep.split_unit is not None else ("episode", *ep.key)
        if ep.is_group:
            group_units[unit].append(ep)
        else:
            solo_units[unit].append(ep)

    s_train, s_val = _split_unit_map(solo_units)
    g_train, g_val = _split_unit_map(group_units)
    if group_units and not g_val and val_fraction > 0.0:
        LOGGER.warning(
            "Group split %r found a single unit, so no group data is held out for validation",
            group_split_mode,
        )
    return ([*s_train, *g_train], [*s_val, *g_val])


def split_prepared_episodes_by_manifest(
    episodes: Sequence[PreparedEpisode],
) -> tuple[list[PreparedEpisode], list[PreparedEpisode], list[PreparedEpisode]]:
    """Partition manifest-tagged episodes into `(train_eps, select_eps, test_eps)`.

    `test_eps` are strictly excluded from both training and epoch selection (`select_eps`).
    """
    train_eps: list[PreparedEpisode] = []
    select_eps: list[PreparedEpisode] = []
    test_eps: list[PreparedEpisode] = []
    for ep in episodes:
        unit = ep.split_unit
        if not unit or unit[0] != "fixed_split" or len(unit) < 2:
            raise ValueError(
                f"Episode {ep.key} is missing fixed_split metadata (got split_unit={unit!r})"
            )
        role = unit[1]
        if role == "train":
            train_eps.append(ep)
        elif role == "select":
            select_eps.append(ep)
        elif role == "test":
            test_eps.append(ep)
        else:
            raise ValueError(f"Unknown fixed_split role {role!r} on episode {ep.key}")
    return train_eps, select_eps, test_eps


@torch.no_grad()
def evaluate_bc(
    model: TacticalPolicyNet,
    episodes: Sequence[PreparedEpisode],
    windows: Sequence[tuple[int, int]],
    cfg: BCTrainConfig,
    device: torch.device,
) -> BCEvalMetrics:
    """Evaluate BC/DAgger model across all validation windows."""
    was_training = model.training
    model.eval()
    chunk_stats: list[dict[str, Any]] = []
    ep_preds = [EpisodeActionPredictions.empty(ep.length) for ep in episodes]
    for start in range(0, len(windows), cfg.batch_size):
        batch_specs = windows[start : start + cfg.batch_size]
        batch = collate_windows(
            episodes,
            batch_specs,
            burn_in=cfg.burn_in,
            train_len=cfg.train_len,
            device=device,
        )
        _, st = compute_bc_chunk_loss(model, batch, cfg, collect_preds=True)
        _record_batch_predictions(
            ep_preds, episodes, batch_specs, cfg.train_len, st.pop("_batch_preds")
        )
        chunk_stats.append(st)
    if was_training:
        model.train()
    metrics = _aggregate_stats(chunk_stats)
    metrics.action_metrics_tol5 = compute_tolerant_action_metrics(
        episodes, ep_preds, tolerance_ticks=DEFAULT_EVENT_TOLERANCE_TICKS
    )
    metrics.action_metrics_tol10 = compute_tolerant_action_metrics(
        episodes, ep_preds, tolerance_ticks=EVENT_TOLERANCE_1S_TICKS
    )
    baseline_ep_preds = _align_baseline_predictions(episodes, ep_preds)
    rule_target_ep_preds = build_rule_target_predictions(episodes, ep_preds)
    metrics.gameplay_target_metrics = compute_gameplay_target_metrics(
        episodes, ep_preds, baseline_preds=rule_target_ep_preds
    )
    metrics.preplay_grading = compute_preplay_grading_report(episodes, ep_preds)
    if baseline_ep_preds is not None:
        metrics.baseline_action_metrics = compute_exact_action_metrics(episodes, baseline_ep_preds)
        metrics.baseline_action_metrics_tol5 = compute_tolerant_action_metrics(
            episodes, baseline_ep_preds, tolerance_ticks=DEFAULT_EVENT_TOLERANCE_TICKS
        )
        metrics.baseline_action_metrics_tol10 = compute_tolerant_action_metrics(
            episodes, baseline_ep_preds, tolerance_ticks=EVENT_TOLERANCE_1S_TICKS
        )
    if rule_target_ep_preds is not None:
        metrics.baseline_gameplay_target_metrics = compute_gameplay_target_metrics(
            episodes, rule_target_ep_preds, baseline_preds=rule_target_ep_preds
        )
    return metrics


def format_action_metrics_comparison(metrics: BCEvalMetrics) -> str:
    """Format a compact side-by-side summary of model vs. simple causal baseline metrics."""
    lines: list[str] = []
    all_keys = list(metrics.action_metrics.keys())
    for k in metrics.baseline_action_metrics:
        if k not in all_keys:
            all_keys.append(k)
    for k in all_keys:
        m_ex = metrics.action_metrics.get(k)
        b_ex = metrics.baseline_action_metrics.get(k)
        if (m_ex is None or (m_ex.support == 0 and m_ex.predicted == 0)) and (
            b_ex is None or (b_ex.support == 0 and b_ex.predicted == 0)
        ):
            continue
        m_t5 = metrics.action_metrics_tol5.get(k)
        b_t5 = metrics.baseline_action_metrics_tol5.get(k)
        m_str = (
            f"{m_ex.true_positives}/{m_ex.support} (FP={m_ex.false_positives})"
            if m_ex is not None
            else "-"
        )
        b_str = (
            f"{b_ex.true_positives}/{b_ex.support} (FP={b_ex.false_positives})"
            if b_ex is not None
            else "-"
        )
        if m_t5 is not None or b_t5 is not None:
            mt5_str = (
                f"{m_t5.true_positives}/{m_t5.support} (FP={m_t5.false_positives})"
                if m_t5 is not None
                else "-"
            )
            bt5_str = (
                f"{b_t5.true_positives}/{b_t5.support} (FP={b_t5.false_positives})"
                if b_t5 is not None
                else "-"
            )
            lines.append(
                f"  {k:24s} exact: model={m_str:20s} base={b_str:20s} | "
                f"tol5: model={mt5_str:20s} base={bt5_str}"
            )
        else:
            lines.append(f"  {k:24s} exact: model={m_str:20s} base={b_str}")
    gtm = metrics.gameplay_target_metrics
    if gtm is not None:
        s = gtm.all
        h = gtm.helpers
        clr = (
            f"{s.clear_choice_tp}/{s.clear_choice_support} ({s.clear_choice_recall:.1%})"
            if s.clear_choice_recall is not None
            else "-"
        )
        tie = (
            f"{s.tie_choice_tp}/{s.tie_choice_support} ({s.tie_choice_recall:.1%})"
            if s.tie_choice_recall is not None
            else "-"
        )
        hlp = (
            f"{h.helpers_on_tank_target_hits}/{h.helpers_on_tank_target_total} "
            f"({h.helpers_on_tank_target_rate:.1%})"
            if h.helpers_on_tank_target_rate is not None
            else "-"
        )
        hlp_stay = (
            f" stay={h.helpers_on_tank_stay_hits}/{h.helpers_on_tank_stay_total}"
            if h.helpers_on_tank_stay_total > 0
            else ""
        )
        ndl_hr = (
            f" ({s.needless_switches_per_fighting_hour:.2f}/hr)"
            if s.needless_switches_per_fighting_hour is not None
            else ""
        )
        lines.append(
            f"  {'target:gameplay':24s} wrong_rank={s.wrong_rank_count}/{s.wrong_rank_graded} "
            f"clear={clr} tie={tie} "
            f"missed={s.missed_switches}/{s.graded_switches} "
            f"needless={s.needless_switches}{ndl_hr} "
            f"equal_flips={s.suppressed_equal_flips} "
            f"legacy_kept_sw={s.suppressed_legacy_kept_switches} "
            f"outside_tie={s.suppressed_outside_tie_choices} "
            f"unobservable={s.unobservable_target_ticks} "
            f"stay_outside_tie={s.stay_best_rank_outside_tie_steps} "
            f"stay_worse={s.stay_worse_rank_steps} "
            f"helpers_on_tank={hlp}{hlp_stay} bars={gtm.bars_passed}"
        )
    return "\n".join(lines)


def summarize_observation_revisions(
    episodes: Sequence[PreparedEpisode],
) -> tuple[tuple[int, ...], dict[str, dict[str, int]]]:
    """Return sorted observation revisions and per-revision episode/frame counts."""
    revs: set[int] = set()
    counts: dict[str, dict[str, int]] = {}
    for ep in episodes:
        if ep.observation_revision is None:
            key = "unknown"
        else:
            revs.add(int(ep.observation_revision))
            key = str(int(ep.observation_revision))
        bucket = counts.setdefault(key, {"episodes": 0, "frames": 0})
        bucket["episodes"] += 1
        bucket["frames"] += ep.length
    ordered_keys = sorted(counts, key=lambda k: (k == "unknown", int(k) if k.isdigit() else 0))
    return tuple(sorted(revs)), {k: counts[k] for k in ordered_keys}


@dataclass(frozen=True, slots=True)
class BCTrainResult:
    """Summary returned by `train_bc`."""

    run_dir: Path
    best_checkpoint: Path
    train_episodes: int
    val_episodes: int
    final_train_metrics: BCEvalMetrics
    best_val_metrics: BCEvalMetrics
    peak_rss_mb: float | None = None
    dataset_action_counts: dict[str, dict[str, int]] = field(default_factory=dict)
    observation_revisions: tuple[int, ...] = ()
    observation_revision_counts: dict[str, dict[str, int]] = field(default_factory=dict)
    test_episodes: int = 0
    best_epoch: int = 0


def train_bc(
    dataset_paths: Sequence[Path | str],
    run_dir: Path | str,
    cfg: BCTrainConfig | None = None,
    *,
    model_config: ModelConfig | None = None,
    featurizer_config: FeaturizerConfig | None = None,
    init_checkpoint: Path | str | None = None,
) -> BCTrainResult:
    """Run Stage 1 BC or Stage 2 DAgger training and save artifacts to `run_dir`."""
    cfg = cfg or BCTrainConfig()
    model_cfg = model_config or ModelConfig()

    random.seed(cfg.seed)
    np.random.seed(cfg.seed)
    torch.manual_seed(cfg.seed)

    use_cuda = cfg.device == "cuda" and torch.cuda.is_available()
    if cfg.device == "cuda" and not use_cuda:
        LOGGER.warning("Requested CUDA for BC training but CUDA is unavailable; using CPU.")
    device = torch.device("cuda", 0) if use_cuda else torch.device("cpu")

    init_sd: dict[str, Tensor] | None = None
    init_ver: int | None = None
    init_fcfg: FeaturizerConfig | None = None
    if init_checkpoint is not None:
        raw = torch.load(Path(init_checkpoint), map_location="cpu", weights_only=True)
        init_sd, init_ver, init_fcfg = unpack_policy_checkpoint_metadata(raw)
        if (
            featurizer_config is not None
            and init_fcfg is not None
            and featurizer_config != init_fcfg
        ):
            raise ValueError(
                "Requested featurizer_config does not match init_checkpoint featurizer_config"
            )

    if featurizer_config is not None:
        resolved_fcfg = featurizer_config
    elif init_fcfg is not None:
        resolved_fcfg = init_fcfg
    else:
        resolved_fcfg = dataclasses.replace(DEFAULT_FEATURIZER_CONFIG, allow_steer=cfg.allow_steer)
    if not cfg.allow_steer and resolved_fcfg.allow_steer:
        raise ValueError(
            "BCTrainConfig.allow_steer=False conflicts with "
            "resolved featurizer_config.allow_steer=True"
        )
    if cfg.policy_version is not None:
        resolved_policy_version = int(cfg.policy_version)
    elif init_checkpoint is not None:
        resolved_policy_version = (init_ver if init_ver is not None else 1) + 1
    else:
        resolved_policy_version = 1

    resolved_paths = resolve_dataset_paths(dataset_paths)
    prepared = load_episodes_from_paths(resolved_paths, cfg, featurizer_config=resolved_fcfg)
    if not prepared:
        raise ValueError("No episodes loaded from dataset_paths")
    dataset_action_counts = summarize_dataset_action_counts(prepared)
    observation_revisions, observation_revision_counts = summarize_observation_revisions(prepared)

    test_eps: list[PreparedEpisode] = []
    if cfg.split_file is not None:
        train_eps, val_eps, test_eps = split_prepared_episodes_by_manifest(prepared)
    else:
        train_eps, val_eps = split_prepared_episodes(
            prepared,
            val_fraction=cfg.val_fraction,
            seed=cfg.seed,
            group_split_mode=cfg.group_split_mode,
        )

    train_windows = build_window_index(
        train_eps, burn_in=cfg.burn_in, train_len=cfg.train_len, stride=cfg.window_stride
    )
    val_windows = build_window_index(
        val_eps, burn_in=cfg.burn_in, train_len=cfg.train_len, stride=cfg.train_len
    )
    if not train_windows:
        raise ValueError("No supervised training windows found (all frames were Model or fallback)")
    if cfg.split_file is not None and not val_windows:
        raise ValueError(
            "Split manifest 'select' stretches produced zero supervised selection windows"
        )

    model = TacticalPolicyNet(model_cfg).to(device)
    if init_sd is not None:
        validated = validate_policy_state_dict(model, init_sd)
        model.load_state_dict({k: v.to(device) for k, v in validated.items()})
        LOGGER.info(
            "Warm-started BC/DAgger from %s (init_version=%s -> saving version=%d)",
            init_checkpoint,
            init_ver,
            resolved_policy_version,
        )

    optimizer = torch.optim.AdamW(model.parameters(), lr=cfg.lr, weight_decay=cfg.weight_decay)

    out_dir = Path(run_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    resolved_fcfg.save_json(out_dir / "featurizer_config.json")
    train_cfg_dict = cfg.to_dict()
    train_cfg_dict["policy_version"] = resolved_policy_version
    dataset_files_record: list[dict[str, Any]] = []
    tie_rule_versions: set[int] = set()
    assists_requested_values: list[int | None] = []
    for fp in resolved_paths:
        excl_path = recording_exclude_path(fp)
        has_excl = excl_path.is_file()
        report_obj = None
        try:
            report_obj = read_recording_report(fp)
        except Exception:
            report_obj = None
        tie_ver = None if report_obj is None else report_obj.target_tie_rule_version
        assists_req = None if report_obj is None else report_obj.assists_requested
        if tie_ver is not None:
            tie_rule_versions.add(int(tie_ver))
        assists_requested_values.append(assists_req)
        dataset_files_record.append(
            {
                "path": str(fp),
                "file": fp.name,
                "sha256": file_sha256(fp),
                "exclude_file": excl_path.name if has_excl else None,
                "exclude_sha256": file_sha256(excl_path) if has_excl else None,
                "target_tie_rule_version": tie_ver,
                "assists_requested": assists_req,
            }
        )

    stay_best_outside_total = sum(
        int((ep.target_stay_best_outside_tie & (ep.sample_weight > 0.0)).sum())
        for ep in prepared
        if ep.target_stay_best_outside_tie is not None
    )
    stay_worse_total = sum(
        int((ep.target_stay_worse_rank & (ep.sample_weight > 0.0)).sum())
        for ep in prepared
        if ep.target_stay_worse_rank is not None
    )
    equal_flip_total = sum(
        int((ep.target_equal_flip & (ep.sample_weight > 0.0)).sum())
        for ep in prepared
        if ep.target_equal_flip is not None
    )
    legacy_kept_switch_total = sum(
        int((ep.target_legacy_kept_switch & (ep.sample_weight > 0.0)).sum())
        for ep in prepared
        if ep.target_legacy_kept_switch is not None
    )
    outside_tie_total = sum(
        int((ep.target_outside_tie_set & (ep.sample_weight > 0.0)).sum())
        for ep in prepared
        if ep.target_outside_tie_set is not None
    )
    unobservable_target_total = sum(
        int((ep.target_outside_entity_list & (ep.sample_weight > 0.0)).sum())
        for ep in prepared
        if ep.target_outside_entity_list is not None
    )
    reported_assists_requested_total: int | None = (
        sum(int(v) for v in assists_requested_values if v is not None)
        if assists_requested_values and all(v is not None for v in assists_requested_values)
        else None
    )
    if stay_worse_total > 0 and tie_rule_versions:
        LOGGER.warning(
            "Target tie-rule audit: stay_worse_rank_steps=%d on tie-rule recording(s); "
            "inspect for a rank/eligibility mismatch",
            stay_worse_total,
        )
    target_tie_audit: dict[str, Any] = {
        "stay_best_rank_outside_tie_steps": stay_best_outside_total,
        "stay_worse_rank_steps": stay_worse_total,
        "suppressed_equal_flips": equal_flip_total,
        "suppressed_legacy_kept_switches": legacy_kept_switch_total,
        "suppressed_outside_tie_choices": outside_tie_total,
        "unobservable_target_ticks": unobservable_target_total,
        "reported_assists_requested": reported_assists_requested_total,
        "target_tie_rule_versions": sorted(tie_rule_versions),
    }

    config_payload: dict[str, Any] = {
        "model": model_cfg.to_dict(),
        "train": train_cfg_dict,
        "dataset_manifest": [str(Path(p).name) for p in dataset_paths],
        "dataset_files": dataset_files_record,
        "observation_revisions": list(observation_revisions),
        "observation_revision_counts": observation_revision_counts,
        "target_tie_audit": target_tie_audit,
        "train_episodes": len(train_eps),
        "val_episodes": len(val_eps),
        "test_episodes": len(test_eps),
    }
    if cfg.split_file is not None:
        manifest_path = Path(cfg.split_file)
        manifest_obj = read_split_manifest(manifest_path)
        config_payload["split_manifest"] = {
            "path": str(manifest_path),
            "sha256": file_sha256(manifest_path),
            **manifest_obj.to_dict(),
            "train_frames": sum(ep.length for ep in train_eps),
            "select_frames": sum(ep.length for ep in val_eps),
            "test_frames": sum(ep.length for ep in test_eps),
        }
    (out_dir / "config.json").write_text(
        json.dumps(config_payload, indent=2) + "\n",
        encoding="utf-8",
    )

    writer: SummaryWriter | None = (
        SummaryWriter(log_dir=str(out_dir / "tb")) if cfg.enable_tensorboard else None
    )

    best_checkpoint = out_dir / "model_best.pt"
    best_val_loss = math.inf
    best_epoch = 0
    best_val_metrics = BCEvalMetrics()
    final_train_metrics = BCEvalMetrics()
    rng = random.Random(cfg.seed)

    train_win_weights = compute_rare_window_weights(
        train_eps, train_windows, train_len=cfg.train_len, rare_weight=cfg.rare_window_weight
    )
    if cfg.rare_window_weight > 1.0:
        n_rare = sum(1 for w in train_win_weights if w > 1.0)
        LOGGER.info(
            "Rare-situation training oversampling active: weight=%.2fx on %d/%d windows (%.1f%%)",
            cfg.rare_window_weight,
            n_rare,
            len(train_windows),
            100.0 * n_rare / max(1, len(train_windows)),
        )

    try:
        for epoch in range(1, cfg.epochs + 1):
            model.train()
            if cfg.rare_window_weight > 1.0:
                shuffled = rng.choices(
                    train_windows, weights=train_win_weights, k=len(train_windows)
                )
            else:
                shuffled = list(train_windows)
                rng.shuffle(shuffled)
            epoch_stats: list[dict[str, Any]] = []
            train_ep_preds = [EpisodeActionPredictions.empty(ep.length) for ep in train_eps]

            for start in range(0, len(shuffled), cfg.batch_size):
                batch_specs = shuffled[start : start + cfg.batch_size]
                batch = collate_windows(
                    train_eps,
                    batch_specs,
                    burn_in=cfg.burn_in,
                    train_len=cfg.train_len,
                    device=device,
                )
                optimizer.zero_grad(set_to_none=True)
                loss, st = compute_bc_chunk_loss(model, batch, cfg, collect_preds=True)
                loss.backward()
                torch.nn.utils.clip_grad_norm_(model.parameters(), cfg.grad_clip_norm)
                optimizer.step()
                _record_batch_predictions(
                    train_ep_preds, train_eps, batch_specs, cfg.train_len, st.pop("_batch_preds")
                )
                epoch_stats.append(st)

            final_train_metrics = _aggregate_stats(epoch_stats)
            final_train_metrics.action_metrics_tol5 = compute_tolerant_action_metrics(
                train_eps, train_ep_preds, tolerance_ticks=DEFAULT_EVENT_TOLERANCE_TICKS
            )
            final_train_metrics.action_metrics_tol10 = compute_tolerant_action_metrics(
                train_eps, train_ep_preds, tolerance_ticks=EVENT_TOLERANCE_1S_TICKS
            )
            train_base_preds = _align_baseline_predictions(train_eps, train_ep_preds)
            train_rule_preds = build_rule_target_predictions(train_eps, train_ep_preds)
            final_train_metrics.gameplay_target_metrics = compute_gameplay_target_metrics(
                train_eps, train_ep_preds, baseline_preds=train_rule_preds
            )
            final_train_metrics.preplay_grading = compute_preplay_grading_report(
                train_eps, train_ep_preds
            )
            if train_base_preds is not None:
                final_train_metrics.baseline_action_metrics = compute_exact_action_metrics(
                    train_eps, train_base_preds
                )
                final_train_metrics.baseline_action_metrics_tol5 = compute_tolerant_action_metrics(
                    train_eps, train_base_preds, tolerance_ticks=DEFAULT_EVENT_TOLERANCE_TICKS
                )
                final_train_metrics.baseline_action_metrics_tol10 = compute_tolerant_action_metrics(
                    train_eps, train_base_preds, tolerance_ticks=EVENT_TOLERANCE_1S_TICKS
                )
            if train_rule_preds is not None:
                final_train_metrics.baseline_gameplay_target_metrics = (
                    compute_gameplay_target_metrics(
                        train_eps, train_rule_preds, baseline_preds=train_rule_preds
                    )
                )
            if val_windows:
                val_metrics = evaluate_bc(model, val_eps, val_windows, cfg, device)
                score = val_metrics.loss
            else:
                val_metrics = final_train_metrics
                score = final_train_metrics.loss

            if cfg.keep_epochs:
                save_policy_weights(
                    model,
                    out_dir / f"model_epoch_{epoch:03d}.pt",
                    policy_version=resolved_policy_version,
                    featurizer_config=resolved_fcfg,
                )

            if score <= best_val_loss:
                best_val_loss = score
                best_epoch = epoch
                best_val_metrics = val_metrics
                save_policy_weights(
                    model,
                    best_checkpoint,
                    policy_version=resolved_policy_version,
                    featurizer_config=resolved_fcfg,
                )

            if writer is not None:
                writer.add_scalar("bc/train_loss", final_train_metrics.loss, epoch)
                writer.add_scalar("bc/val_loss", val_metrics.loss, epoch)
                writer.add_scalar("bc/val_steer_mse", val_metrics.steer_mse, epoch)
                for h, acc in val_metrics.head_accuracy.items():
                    writer.add_scalar(f"bc/val_acc_{h}", acc, epoch)
                for h, cnt in final_train_metrics.masked_human_action_count.items():
                    writer.add_scalar(f"bc/masked_human_{h}", cnt, epoch)
                for r, rec in val_metrics.rare_recall.items():
                    writer.add_scalar(f"bc/val_recall_{r}", rec, epoch)
    finally:
        if writer is not None:
            writer.close()

    peak_rss_mb = _process_peak_rss_mb()
    (out_dir / "metrics.json").write_text(
        json.dumps(
            {
                "peak_rss_mb": peak_rss_mb,
                "best_epoch": best_epoch,
                "observation_revisions": list(observation_revisions),
                "observation_revision_counts": observation_revision_counts,
                "target_tie_audit": target_tie_audit,
                "dataset_action_counts": dataset_action_counts,
                "final_train_metrics": final_train_metrics.to_dict(),
                "best_val_metrics": best_val_metrics.to_dict(),
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )

    return BCTrainResult(
        run_dir=out_dir,
        best_checkpoint=best_checkpoint,
        train_episodes=len(train_eps),
        val_episodes=len(val_eps),
        final_train_metrics=final_train_metrics,
        best_val_metrics=best_val_metrics,
        peak_rss_mb=peak_rss_mb,
        dataset_action_counts=dataset_action_counts,
        observation_revisions=observation_revisions,
        observation_revision_counts=observation_revision_counts,
        test_episodes=len(test_eps),
        best_epoch=best_epoch,
    )


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Stage 1 Behavior Cloning / Stage 2 DAgger trainer for eq-client melee policy."
    )
    parser.add_argument(
        "--dataset",
        nargs="+",
        required=True,
        help="One or more .eqtraj files or directories containing .eqtraj files.",
    )
    parser.add_argument("--run-dir", required=True, help="Output directory under runs/<run_name>.")
    parser.add_argument(
        "--init-checkpoint",
        default=None,
        help="Optional Stage 1 checkpoint (.pt) to warm-start Stage 2 DAgger (weights_only=True).",
    )
    parser.add_argument("--burn-in", type=int, default=32)
    parser.add_argument("--train-len", type=int, default=64)
    parser.add_argument("--batch-size", type=int, default=32)
    parser.add_argument("--epochs", type=int, default=10)
    parser.add_argument("--lr", type=float, default=3e-4)
    parser.add_argument("--val-fraction", type=float, default=0.1)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--device", choices=["cuda", "cpu"], default="cuda")
    parser.add_argument(
        "--policy-version",
        type=int,
        default=None,
        help="Explicit checkpoint policy_version (defaults to 1, or init version + 1 for DAgger).",
    )
    parser.add_argument("--no-tensorboard", action="store_true")
    parser.add_argument(
        "--allow-legacy-recordings",
        action="store_true",
        help=(
            "Allow recordings without a valid report sidecar or with another "
            "observation_revision (for tests only; never enabled by default)."
        ),
    )
    parser.add_argument(
        "--disable-steer",
        action="store_true",
        help=(
            "Mask out LocomotionMode::Steer (and continuous steer) during both training and "
            "serving; use for heuristic-only Stage 1 recordings that contain no Steer actions."
        ),
    )
    parser.add_argument(
        "--group-split",
        choices=list(GROUP_SPLIT_MODES),
        default="episode",
        help=(
            "How group recordings are split between train and val: 'episode' (per episode_id), "
            "'stretch' (synchronized time stretches for all members together), or 'file' "
            "(whole group files together)."
        ),
    )
    parser.add_argument(
        "--group-stretch-sec",
        type=float,
        default=120.0,
        help="Synchronized stretch length in seconds when --group-split stretch is used.",
    )
    parser.add_argument(
        "--split-file",
        default=None,
        help=(
            "Optional JSON split manifest with explicit 'select' (epoch selection only) and "
            "'test' (fully held-out) stretches, each with its own start_sec/end_sec."
        ),
    )
    parser.add_argument(
        "--keep-epochs",
        action="store_true",
        help="Also save `model_epoch_NNN.pt` after each epoch alongside `model_best.pt`.",
    )
    parser.add_argument(
        "--no-tie-set-loss",
        action="store_true",
        help=(
            "Disable multi-positive tie-set target loss and equal-flip suppression "
            "(revert target_ptr head to single-label CE for ablations)."
        ),
    )
    parser.add_argument(
        "--rare-window-weight",
        type=float,
        default=1.0,
        help=(
            "Situation-based training window oversampling weight in [1.0, 5.0] for AttackOff, "
            "MainTank entity switch, and segment-start auto_attack windows (never used in eval)."
        ),
    )
    return parser


def main(argv: list[str] | None = None) -> None:
    logging.basicConfig(
        level=logging.INFO, format="%(asctime)s %(levelname)s %(name)s: %(message)s"
    )
    args = build_arg_parser().parse_args(argv)
    cfg = BCTrainConfig(
        burn_in=args.burn_in,
        train_len=args.train_len,
        batch_size=args.batch_size,
        epochs=args.epochs,
        lr=args.lr,
        val_fraction=args.val_fraction,
        seed=args.seed,
        device=args.device,
        policy_version=args.policy_version,
        enable_tensorboard=not args.no_tensorboard,
        allow_legacy_recordings=args.allow_legacy_recordings,
        allow_steer=not args.disable_steer,
        group_split_mode=args.group_split,
        group_stretch_sec=args.group_stretch_sec,
        split_file=args.split_file,
        keep_epochs=args.keep_epochs,
        use_tie_set_loss=not args.no_tie_set_loss,
        rare_window_weight=args.rare_window_weight,
    )
    res = train_bc(args.dataset, args.run_dir, cfg, init_checkpoint=args.init_checkpoint)
    LOGGER.info(
        "BC/DAgger complete: train_loss=%.4f val_loss=%.4f revisions=%s checkpoint=%s",
        res.final_train_metrics.loss,
        res.best_val_metrics.loss,
        list(res.observation_revisions),
        res.best_checkpoint,
    )
    comparison = format_action_metrics_comparison(res.best_val_metrics)
    if comparison:
        LOGGER.info("Best validation model vs. simple baseline:\n%s", comparison)
    if res.best_val_metrics.preplay_grading is not None:
        LOGGER.info(
            "\n%s",
            format_preplay_grading_comparison(
                res.best_val_metrics.preplay_grading,
                res.final_train_metrics.preplay_grading,
            ),
        )


if __name__ == "__main__":
    main()
