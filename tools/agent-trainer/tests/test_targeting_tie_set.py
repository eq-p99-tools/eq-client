"""Unit and wiring tests for anchor tie-set targeting, multi-positive loss, and gameplay bars."""

from __future__ import annotations

import dataclasses
import json
import logging
from pathlib import Path

import pytest
import torch

from eq_agent_trainer.constants import OBS_SCHEMA_VERSION, OBSERVATION_REVISION
from eq_agent_trainer.contract import (
    ActorObs,
    AgentEvent,
    AgentIntent,
    AgentObservation,
    CampFilter,
    CombatIntent,
    GoalDirective,
    GroupMemberObs,
    LocomotionIntent,
    TargetAction,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.dataset import (
    RecordingGap,
    RecordingReport,
    read_recording_report,
    recording_report_path,
    write_eqtraj,
    write_recording_report,
)
from eq_agent_trainer.featurizer import (
    TARGET_PTR_ASSIST_OFFSET,
    TARGET_PTR_CLEAR,
    TARGET_PTR_DIM,
    TARGET_PTR_ENTITY_OFFSET,
    TARGET_PTR_NO_CHANGE,
)
from eq_agent_trainer.model import TacticalPolicyNet
from eq_agent_trainer.targeting import (
    DEFAULT_TARGET_QUALITY_BARS,
    TankFocus,
    TargetQualityBars,
    build_tank_focus_snapshots,
    build_tank_target_timeline,
    build_target_training_supervision,
    compute_gameplay_target_metrics,
    compute_target_tie_set,
    current_role,
    evaluate_target_quality_bars,
    hp_within_tie,
    lookup_tank_target_spawn_id,
    opponent_priority_rank,
    rule_picks_outside_entities,
    tank_choice_from_obs,
    validate_target_tie_rule_version,
)
from eq_agent_trainer.train_bc import (
    BCTrainConfig,
    EpisodeActionPredictions,
    _masked_head_ce,
    _masked_head_set_loss,
    build_arg_parser,
    collate_windows,
    compute_bc_chunk_loss,
    format_action_metrics_comparison,
    load_episodes_from_paths,
    prepare_episode,
    train_bc,
)
from tests.synthetic_fixtures import make_actor, make_group_obs, make_solo_obs


def _clean_solo_obs(
    *,
    role: str = "MainTank",
    nearby: tuple[ActorObs, ...],
    target: ActorObs | None = None,
    tick_ms: int = 1000,
) -> AgentObservation:
    raw = make_solo_obs(tick_ms=tick_ms)
    return dataclasses.replace(
        raw,
        goal=GoalDirective(
            kind="HoldCamp",
            x=10.0,
            y=20.0,
            z=0.0,
            radius=40.0,
            role=role,  # type: ignore[arg-type]
            camp_filter=CampFilter(allow_neutral=False),
        ),
        self_state=dataclasses.replace(raw.self_state, pos=(10.0, 20.0, 0.0), vel=(0.0, 0.0, 0.0)),
        target=target,
        nearby=nearby,
        group=(),
        events=(),
    )


def _frame(
    obs: AgentObservation,
    *,
    agent_id: int = 0,
    session_id: int = 1,
    episode_id: int = 1,
    tick_id: int = 0,
    target_action: TargetAction | None = None,
    source_kind: str = "Heuristic",
) -> TrajectoryFrame:
    return TrajectoryFrame(
        schema_version=OBS_SCHEMA_VERSION,
        agent_id=agent_id,
        session_id=session_id,
        control_epoch=1,
        episode_id=episode_id,
        tick_id=tick_id,
        episode_reset=(tick_id == 0),
        recurrent_reset=(tick_id == 0),
        fallback_tick=False,
        source=TrajectorySource(kind=source_kind),  # type: ignore[arg-type]
        obs=obs,
        intent=AgentIntent(
            locomotion=LocomotionIntent(kind="Idle"),
            combat=CombatIntent(target=target_action),
        ),
        applied_steer=(0.0, 0.0, 0.0),
    )


def test_tie_set_sequential_narrowing_order_independent_and_inclusive() -> None:
    """Sequential narrowing: tank -> in_melee_range -> min_hp+5 -> min_dist+2, order-independent."""
    # Step 2 (melee reach beats closer/lower-HP out-of-reach):
    # A (in reach, 80 HP, 10.0u), B (in reach, 85 HP, 12.0u), C (in reach, 80 HP, 13.5u -> >+2.0u),
    # D (in reach, 86 HP -> >+5 HP), E (out of reach, 20 HP, 15.0u -> dropped at step 2!).
    mob_a = make_actor(
        spawn_id=201, revision=1, distance=10.0, hp_pct=80, in_melee_range=True, is_hitting_me=True
    )
    mob_b = make_actor(
        spawn_id=202, revision=1, distance=12.0, hp_pct=85, in_melee_range=True, is_hitting_me=True
    )
    mob_c = make_actor(
        spawn_id=203, revision=1, distance=13.5, hp_pct=80, in_melee_range=True, is_hitting_me=True
    )
    mob_d = make_actor(
        spawn_id=204, revision=1, distance=10.5, hp_pct=86, in_melee_range=True, is_hitting_me=True
    )
    mob_e = make_actor(
        spawn_id=205, revision=1, distance=15.0, hp_pct=20, in_melee_range=False, is_hitting_me=True
    )
    mobs = (mob_a, mob_b, mob_c, mob_d, mob_e)
    obs = _clean_solo_obs(role="MainTank", nearby=mobs, target=None)

    tie = compute_target_tie_set(obs, mobs)
    assert tie.best_rank == 1
    assert not tie.present_target_keeps
    assert tie.anchor_slot == 0
    assert tie.tie_slots == (0, 1)

    # Order independence: reversing the entity list yields the exact same spawn_id set!
    rev = tuple(reversed(mobs))
    tie_rev = compute_target_tie_set(obs, rev)
    assert {rev[s].spawn_id for s in tie_rev.tie_slots} == {201, 202}
    assert rev[tie_rev.anchor_slot].spawn_id == 201  # type: ignore[index]

    # Step 1 (tank's creature wins among best_rank even when out of reach & higher HP):
    tie_tank = compute_target_tie_set(obs, mobs, tank_target_spawn_id=205)
    assert tie_tank.tie_slots == (4,)
    assert tie_tank.anchor_slot == 4


def test_tie_set_health_before_distance_unknown_hp_and_all_out_of_reach() -> None:
    """Among equally reachable mobs: known HP beats unknown, all-unknown stays, HP beats dist."""
    assert hp_within_tie(None, None)
    assert not hp_within_tie(None, 100)
    assert not hp_within_tie(0, None)
    assert hp_within_tie(50, 55)
    assert not hp_within_tie(50, 56)

    # 1. Both out of reach -> everyone stays at step 2. Lower HP (50) beats closer (8u, 90 HP)
    # and unknown HP (None), even though 50 HP is farther (16u).
    mob_near_hi = make_actor(
        spawn_id=300, revision=1, distance=8.0, hp_pct=90, in_melee_range=False, is_hitting_me=True
    )
    mob_far_lo = make_actor(
        spawn_id=301, revision=1, distance=16.0, hp_pct=50, in_melee_range=False, is_hitting_me=True
    )
    mob_unk = make_actor(
        spawn_id=150,
        revision=1,
        distance=8.0,
        hp_pct=None,
        in_melee_range=False,
        is_hitting_me=True,
    )
    mobs = (mob_near_hi, mob_far_lo, mob_unk)
    obs = _clean_solo_obs(role="MainTank", nearby=mobs)
    tie = compute_target_tie_set(obs, mobs)
    assert tie.tie_slots == (1,)
    assert tie.anchor_slot == 1

    # 2. All unknown HP -> step 3 keeps all, step 4 narrows by distance +2.0, step 5 lowest ID.
    u1 = make_actor(spawn_id=300, revision=1, distance=8.0, hp_pct=None, is_hitting_me=True)
    u2 = make_actor(spawn_id=150, revision=1, distance=9.5, hp_pct=None, is_hitting_me=True)
    u3 = make_actor(spawn_id=100, revision=1, distance=11.0, hp_pct=None, is_hitting_me=True)
    tie_u = compute_target_tie_set(obs, (u1, u2, u3))
    assert tie_u.tie_slots == (0, 1)
    assert tie_u.anchor_slot == 1  # lowest spawn_id (150 < 300) among {u1, u2}


def test_priority_ranks_prevent_lower_rank_joining_tie_set() -> None:
    """Priority tiers strictly outrank proximity across MainTank, MeleeDps, and Solo."""
    self_pos = (10.0, 20.0, 0.0)
    hitting_grp = make_actor(spawn_id=1, distance=25.0, hp_pct=80, hitting_group_member=105)
    hitting_me = make_actor(spawn_id=2, distance=2.0, hp_pct=80, is_hitting_me=True)
    runner = make_actor(
        spawn_id=3,
        distance=18.0,
        hp_pct=20,
        pos=(20.0, 20.0, 0.0),
        vel=(5.0, 0.0, 0.0),
    )
    calm = make_actor(spawn_id=4, distance=1.0, hp_pct=80)

    assert opponent_priority_rank(hitting_grp, "MainTank", self_pos) == 0
    assert opponent_priority_rank(hitting_me, "MainTank", self_pos) == 1
    assert opponent_priority_rank(runner, "MainTank", self_pos) == 2
    assert opponent_priority_rank(calm, "MainTank", self_pos) == 3

    assert opponent_priority_rank(runner, "MeleeDps", self_pos) == 0
    assert opponent_priority_rank(hitting_grp, "MeleeDps", self_pos) == 1
    assert opponent_priority_rank(calm, "MeleeDps", self_pos) == 1

    assert opponent_priority_rank(runner, "Solo", self_pos) == 0
    assert opponent_priority_rank(calm, "Solo", self_pos, solo_committed=True) == 1
    assert opponent_priority_rank(hitting_me, "Solo", self_pos) == 2
    assert opponent_priority_rank(calm, "Solo", self_pos) == 3

    # Solo HoldCamp with auto_attack_on commits to in-melee current target over a fresh add!
    obs_solo = _clean_solo_obs(role="Solo", nearby=(hitting_me, calm), target=calm)
    obs_solo = dataclasses.replace(
        obs_solo, self_state=dataclasses.replace(obs_solo.self_state, auto_attack_on=True)
    )
    tie_solo = compute_target_tie_set(obs_solo, (hitting_me, calm))
    assert tie_solo.best_rank == 1
    assert tie_solo.present_target_keeps
    assert tie_solo.tie_slots == (1,)

    # Even though hitting_me is much closer (2.0u), MainTank best_rank is 0 (hitting_grp only).
    obs = _clean_solo_obs(role="MainTank", nearby=(hitting_me, hitting_grp))
    tie = compute_target_tie_set(obs, (hitting_me, hitting_grp))
    assert tie.best_rank == 0
    assert tie.anchor_slot == 1
    assert tie.tie_slots == (1,)


def test_tank_choice_from_obs_matches_heuristic_rs() -> None:
    """`tank_choice_from_obs` prefers latest melee swing by tank, else lowest attacker key."""
    raw_grp = make_group_obs(tick_ms=2000)
    mob_a = make_actor(spawn_id=501, revision=1, distance=10.0, hitting_group_member=101)
    mob_b = make_actor(spawn_id=502, revision=1, distance=8.0, hitting_group_member=101)

    # No melee swing from tank -> lowest (spawn_id, revision) hitting tank (501 < 502).
    obs_no_swing = dataclasses.replace(raw_grp, nearby=(mob_b, mob_a), events=())
    assert tank_choice_from_obs(obs_no_swing, (mob_b, mob_a)) == 501

    # Melee CombatHit by tank (101) onto 502 takes precedence over attacker 501.
    swing_ev = AgentEvent(
        kind="CombatHit", attacker_id=101, defender_id=502, damage=15, is_melee=True
    )
    obs_swing = dataclasses.replace(raw_grp, nearby=(mob_b, mob_a), events=(swing_ev,))
    assert tank_choice_from_obs(obs_swing, (mob_b, mob_a)) == 502
    tie = compute_target_tie_set(obs_swing, (mob_b, mob_a))
    assert tie.tie_slots == (0,)  # mob_b at slot 0 selected at Step 1 without cross-client peek!


def test_supervision_equal_flip_legacy_kept_switch_and_stay_diagnostics() -> None:
    """Verify multi-positive mask, equal-flip vs legacy-kept suppression, and stay checks."""
    mob_a = make_actor(
        spawn_id=201, revision=1, distance=10.0, hp_pct=80, in_melee_range=True, is_hitting_me=True
    )
    mob_b = make_actor(
        spawn_id=202, revision=1, distance=11.0, hp_pct=82, in_melee_range=True, is_hitting_me=True
    )
    # Out of melee reach & 40% HP: excluded from new-target tie set by Step 2 (in_melee_range).
    mob_far = make_actor(
        spawn_id=203, revision=1, distance=18.0, hp_pct=40, in_melee_range=False, is_hitting_me=True
    )
    mobs = (mob_a, mob_b, mob_far)

    # 1. Choosing a NEW target (target=None) -> multi-positive {0, 1}, NOT suppressed.
    obs_no_target = _clean_solo_obs(role="MainTank", nearby=mobs, target=None)
    sup_new = build_target_training_supervision(obs_no_target, mobs, TARGET_PTR_ENTITY_OFFSET + 1)
    assert bool(sup_new.positive_mask[TARGET_PTR_ENTITY_OFFSET + 0])
    assert bool(sup_new.positive_mask[TARGET_PTR_ENTITY_OFFSET + 1])
    assert not bool(sup_new.positive_mask[TARGET_PTR_ENTITY_OFFSET + 2])
    assert not sup_new.suppress_target_loss
    assert not sup_new.flipped_between_equals
    assert not sup_new.legacy_switch_from_kept
    assert not sup_new.stay_best_rank_outside_tie
    assert not sup_new.stay_worse_rank

    # 2. Legacy recording switching AWAY from kept best-rank mob_far to nearer mob_b -> suppressed
    # as `legacy_switch_from_kept` (distinct from `flipped_between_equals`).
    obs_from_far = _clean_solo_obs(role="MainTank", nearby=mobs, target=mob_far)
    sup_legacy = build_target_training_supervision(obs_from_far, mobs, TARGET_PTR_ENTITY_OFFSET + 1)
    assert sup_legacy.suppress_target_loss
    assert sup_legacy.legacy_switch_from_kept
    assert not sup_legacy.flipped_between_equals

    # 3. Flipping between equals (mob_a -> mob_b, both in tie_slots) -> suppressed equal flip!
    obs_on_a = _clean_solo_obs(role="MainTank", nearby=mobs, target=mob_a)
    sup_flip = build_target_training_supervision(obs_on_a, mobs, TARGET_PTR_ENTITY_OFFSET + 1)
    assert sup_flip.flipped_between_equals
    assert not sup_flip.legacy_switch_from_kept
    assert not sup_flip.stay_best_rank_outside_tie
    assert not sup_flip.stay_worse_rank
    assert sup_flip.suppress_target_loss

    # 4. Staying (NoChange) on mob_far (40% HP, best_rank=1, outside tie set) -> simply right!
    # Not suppressed from loss, recorded in diagnostic counter `stay_best_rank_outside_tie`.
    sup_stay_far = build_target_training_supervision(obs_from_far, mobs, TARGET_PTR_NO_CHANGE)
    assert sup_stay_far.stay_best_rank_outside_tie
    assert not sup_stay_far.stay_worse_rank
    assert not sup_stay_far.flipped_between_equals
    assert not sup_stay_far.legacy_switch_from_kept
    assert not sup_stay_far.suppress_target_loss
    assert bool(sup_stay_far.positive_mask[TARGET_PTR_NO_CHANGE])

    # 5. Staying (NoChange) on mob_a (inside tie_slots) -> normal stay, NOT flagged.
    sup_stay_ok = build_target_training_supervision(obs_on_a, mobs, TARGET_PTR_NO_CHANGE)
    assert not sup_stay_ok.stay_best_rank_outside_tie
    assert not sup_stay_ok.stay_worse_rank
    assert not sup_stay_ok.suppress_target_loss

    # 6. Staying (NoChange) on worse-rank mob (rank 3 vs best_rank 1) -> `stay_worse_rank` check.
    mob_calm = make_actor(spawn_id=204, revision=1, distance=18.0, hp_pct=80, is_hitting_me=False)
    obs_worse = _clean_solo_obs(role="MainTank", nearby=(mob_a, mob_calm), target=mob_calm)
    sup_worse = build_target_training_supervision(
        obs_worse, (mob_a, mob_calm), TARGET_PTR_NO_CHANGE
    )
    assert not sup_worse.stay_best_rank_outside_tie
    assert sup_worse.stay_worse_rank
    assert not sup_worse.suppress_target_loss

    # 7. Legacy `Assist` away from a kept best-rank target -> suppressed as legacy kept switch;
    # `Clear` stays supervised!
    sup_assist_kept = build_target_training_supervision(
        obs_from_far, mobs, TARGET_PTR_ASSIST_OFFSET + 0
    )
    assert sup_assist_kept.suppress_target_loss
    assert sup_assist_kept.legacy_switch_from_kept
    assert not sup_assist_kept.flipped_between_equals

    sup_clear_kept = build_target_training_supervision(obs_from_far, mobs, TARGET_PTR_CLEAR)
    assert not sup_clear_kept.suppress_target_loss
    assert not sup_clear_kept.legacy_switch_from_kept
    assert bool(sup_clear_kept.positive_mask[TARGET_PTR_CLEAR])


def test_legacy_assist_away_from_kept_target_suppressed_and_excluded_from_grading() -> None:
    """Legacy `Assist` on a kept best-rank target skips loss, missed_switches, assist_or_tank."""
    raw_grp = make_group_obs(tick_ms=2000)
    mob_a = make_actor(spawn_id=501, revision=7, distance=8.0, hp_pct=80, hitting_group_member=101)
    mob_b = make_actor(spawn_id=502, revision=9, distance=12.0, hp_pct=90, hitting_group_member=101)
    # Helper already has permitted best-rank mob_a (`present_target_keeps=True`), yet legacy
    # recording emits `Assist(tank)` while tank is on mob_b. Tick 1 emits Clear (stays taught).
    # Tick 2 has target=None (a genuine rule switch that NoChange misses).
    obs_kept = dataclasses.replace(raw_grp, target=mob_a, nearby=(mob_a, mob_b), events=())
    obs_need = dataclasses.replace(
        raw_grp, tick_ms=2200, target=None, nearby=(mob_a, mob_b), events=()
    )
    f0 = _frame(
        obs_kept,
        tick_id=0,
        target_action=TargetAction(kind="Assist", member_spawn_id=101, member_revision=2),
    )
    f1 = _frame(
        dataclasses.replace(obs_kept, tick_ms=2100),
        tick_id=1,
        target_action=TargetAction(kind="Clear"),
    )
    f2 = _frame(
        obs_need,
        tick_id=2,
        target_action=TargetAction(kind="Select", spawn_id=501, revision=7),
    )
    cfg = BCTrainConfig(burn_in=0, train_len=3, device="cpu", use_bf16=False)
    ep = prepare_episode((1, 20, 1), [f0, f1, f2], cfg, tank_target_spawn_ids=[502, 502, 502])
    assert ep.target_loss_suppressed is not None
    assert ep.target_legacy_kept_switch is not None
    assert bool(ep.target_loss_suppressed[0])
    assert bool(ep.target_legacy_kept_switch[0])
    assert not bool(ep.target_loss_suppressed[1])  # Clear stays taught!
    assert not bool(ep.target_legacy_kept_switch[1])

    # Model stays (`NoChange`) on all ticks: tick 0 (legacy Assist) is NOT in rule_switches or
    # assist_or_tank_direct; tick 2 (rule switch with target=None) IS missed!
    preds = EpisodeActionPredictions.empty(3)
    preds.ptr_valid[:] = True
    rep = compute_gameplay_target_metrics([ep], [preds])
    assert rep.all.suppressed_legacy_kept_switches == 1
    assert rep.all.suppressed_equal_flips == 0
    assert rep.all.graded_switches == 1
    assert rep.all.missed_switches == 1
    assert rep.helpers.assist_or_tank_direct_support == 0


def test_masked_head_set_loss_matches_ce_for_singleton_and_respects_ties_and_suppression() -> None:
    """Set loss equals CE for `|S|==1`, rewards any tie member, and zeroes suppressed ticks."""
    torch.manual_seed(7)
    logits = torch.randn(2, 3, TARGET_PTR_DIM, requires_grad=True)
    labels = torch.tensor([[0, TARGET_PTR_ENTITY_OFFSET, TARGET_PTR_ENTITY_OFFSET + 1], [0, 0, 0]])
    mask = torch.zeros(2, 3, TARGET_PTR_DIM, dtype=torch.bool)
    mask[:, :, 0] = True
    mask[:, :, TARGET_PTR_ENTITY_OFFSET : TARGET_PTR_ENTITY_OFFSET + 3] = True
    base_w = torch.ones(2, 3, dtype=torch.float32)
    is_human = torch.zeros(2, 3, dtype=torch.bool)
    suppress = torch.zeros(2, 3, dtype=torch.bool)

    # 1. Singleton positive_mask matches _masked_head_ce in loss and gradient.
    singleton_pos = torch.nn.functional.one_hot(labels, num_classes=TARGET_PTR_DIM).bool()
    logits_ce = logits.detach().clone().requires_grad_(True)
    loss_ce, *_ = _masked_head_ce(logits_ce, labels, mask, base_w, is_human, non_noop_weight=4.0)
    loss_ce.backward()

    logits_set = logits.detach().clone().requires_grad_(True)
    loss_set, *_ = _masked_head_set_loss(
        logits_set,
        labels,
        mask,
        singleton_pos,
        suppress,
        base_w,
        is_human,
        non_noop_weight=4.0,
    )
    loss_set.backward()
    assert torch.allclose(loss_set, loss_ce, atol=1e-6)
    assert logits_set.grad is not None and logits_ce.grad is not None
    assert torch.allclose(logits_set.grad, logits_ce.grad, atol=1e-6)

    # 2. Multi-positive set {slot 0, slot 1}: confidence on slot 1 alone gives near-zero loss even
    # when recorded label was slot 0.
    tie_logits = torch.full((1, 1, TARGET_PTR_DIM), -10.0)
    tie_logits[0, 0, TARGET_PTR_ENTITY_OFFSET + 1] = 10.0
    tie_logits.requires_grad_(True)
    tie_labels = torch.tensor([[TARGET_PTR_ENTITY_OFFSET + 0]])
    tie_pos = torch.zeros(1, 1, TARGET_PTR_DIM, dtype=torch.bool)
    tie_pos[0, 0, TARGET_PTR_ENTITY_OFFSET + 0] = True
    tie_pos[0, 0, TARGET_PTR_ENTITY_OFFSET + 1] = True
    tie_loss, _, _, corr, val_cnt, _, _ = _masked_head_set_loss(
        tie_logits,
        tie_labels,
        mask[:1, :1],
        tie_pos,
        suppress[:1, :1],
        base_w[:1, :1],
        is_human[:1, :1],
        non_noop_weight=4.0,
    )
    assert float(tie_loss.item()) < 1e-4
    assert corr == 1 and val_cnt == 1

    # 3. Suppressed tick produces exactly 0.0 loss and 0.0 gradient while remaining valid in mask.
    sup_logits = torch.randn(1, 1, TARGET_PTR_DIM, requires_grad=True)
    sup_flag = torch.tensor([[True]])
    sup_loss, _, _, sup_corr, sup_cnt, _, sup_valid = _masked_head_set_loss(
        sup_logits,
        tie_labels,
        mask[:1, :1],
        tie_pos,
        sup_flag,
        base_w[:1, :1],
        is_human[:1, :1],
        non_noop_weight=4.0,
    )
    sup_loss.backward()
    assert float(sup_loss.item()) == 0.0
    assert sup_corr == 0 and sup_cnt == 0
    assert bool(sup_valid[0, 0].item())
    assert sup_logits.grad is not None and float(sup_logits.grad.abs().max().item()) == 0.0


def test_suppressed_target_tick_preserves_other_head_losses_and_no_tie_set_flag() -> None:
    """Suppressing target loss on equal-flip/ambiguous-stay keeps other heads supervised."""
    mob_a = make_actor(spawn_id=201, revision=1, distance=10.0, hp_pct=80, is_hitting_me=True)
    mob_b = make_actor(spawn_id=202, revision=1, distance=10.5, hp_pct=81, is_hitting_me=True)
    obs = _clean_solo_obs(role="MainTank", nearby=(mob_a, mob_b), target=mob_a)
    frames = [
        _frame(
            dataclasses.replace(obs, tick_ms=1000 + t * 100),
            tick_id=t,
            target_action=TargetAction(kind="Select", spawn_id=202, revision=1),
        )
        for t in range(4)
    ]
    cfg_on = BCTrainConfig(burn_in=1, train_len=3, device="cpu", use_bf16=False)
    cfg_off = dataclasses.replace(cfg_on, use_tie_set_loss=False)
    ep = prepare_episode((0, 1, 1), frames, cfg_on)
    assert ep.target_loss_suppressed is not None and bool(ep.target_loss_suppressed.all())

    batch = collate_windows([ep], [(0, 1)], burn_in=1, train_len=3)
    model = TacticalPolicyNet()
    loss_on, st_on = compute_bc_chunk_loss(model, batch, cfg_on)
    loss_off, st_off = compute_bc_chunk_loss(model, batch, cfg_off)

    # With tie-set loss enabled, target_ptr is suppressed (total=0), yet other heads remain > 0.
    assert st_on["total"]["target_ptr"] == 0
    assert st_on["total"]["locomotion_mode"] == 3
    assert float(loss_on.item()) > 0.0
    # With --no-tie-set-loss, target_ptr reverts to standard CE and counts all 3 ticks.
    assert st_off["total"]["target_ptr"] == 3
    assert not torch.isclose(loss_on, loss_off)


def test_gameplay_target_metrics_bars_stay_is_needless_if_left_and_helper_direct_select() -> None:
    """Verify helper fight-visibility gating, needless switches, direct credit, and passed_all."""
    raw_grp = make_group_obs(tick_ms=2000)
    # Pre-blow pull: tank selected mob_tank (502), but no blow/aggro is visible to helper yet
    # (on AssistMember, goal_authorized is False before fight starts, matching goal.rs).
    mob_near_calm = make_actor(
        spawn_id=501, revision=7, distance=8.0, hp_pct=90, is_hitting_me=False
    )
    mob_near_unauth = dataclasses.replace(mob_near_calm, goal_authorized=False)
    mob_tank_calm = make_actor(
        spawn_id=502,
        revision=9,
        distance=16.0,
        hp_pct=100,
        is_hitting_me=False,
        goal_authorized=False,
    )
    # Active fight: mob_tank is now hitting tank (101), so helper sees the fight.
    mob_tank_aggro = make_actor(
        spawn_id=502,
        revision=9,
        distance=16.0,
        hp_pct=40,
        is_hitting_me=False,
        hitting_group_member=101,
    )
    obs_pre_blow = dataclasses.replace(
        raw_grp,
        self_state=dataclasses.replace(raw_grp.self_state, auto_attack_on=False),
        target=None,
        nearby=(mob_near_unauth, mob_tank_calm),
        events=(),
    )
    obs_stay = dataclasses.replace(
        raw_grp, target=mob_tank_aggro, nearby=(mob_near_calm, mob_tank_aggro), events=()
    )
    obs_assist = dataclasses.replace(
        raw_grp,
        tick_ms=2200,
        target=None,
        nearby=(mob_near_calm, mob_tank_aggro),
        events=(),
    )

    # Tick 0: pre-blow (helper waits -> NOT counted against helpers_on_tank_target).
    # Tick 1: helper stays on mob_tank_aggro (kept best-rank target).
    # Tick 2: helper assists tank (gt = Assist(tank)); model selects mob_tank directly!
    f0 = _frame(obs_pre_blow, tick_id=0, target_action=None)
    f1 = _frame(dataclasses.replace(obs_stay, tick_ms=2100), tick_id=1, target_action=None)
    f2 = _frame(
        obs_assist,
        tick_id=2,
        target_action=TargetAction(kind="Assist", member_spawn_id=101, member_revision=2),
    )
    cfg = BCTrainConfig(burn_in=0, train_len=3, device="cpu", use_bf16=False)
    ep = prepare_episode((1, 10, 1), [f0, f1, f2], cfg, tank_target_spawn_ids=[502, 502, 502])
    assert ep.target_helper_sees_fight is not None
    assert not bool(ep.target_helper_sees_fight[0])
    assert bool(ep.target_helper_sees_fight[1])
    assert bool(ep.target_helper_sees_fight[2])
    assert ep.target_tank_entity_slot is not None and int(ep.target_tank_entity_slot[2]) == 1

    preds = EpisodeActionPredictions.empty(3)
    preds.ptr_valid[:] = True
    preds.ptr_pred[0] = TARGET_PTR_NO_CHANGE  # waiting before first blow
    preds.ptr_pred[1] = TARGET_PTR_NO_CHANGE  # stays on mob_tank
    preds.ptr_pred[2] = TARGET_PTR_ENTITY_OFFSET + 1  # directly selects tank's mob

    assert ep.target_tank_assist_slot is not None
    base_preds = EpisodeActionPredictions.empty(3)
    base_preds.ptr_valid[:] = True
    base_preds.ptr_pred[0] = TARGET_PTR_NO_CHANGE
    base_preds.ptr_pred[1] = TARGET_PTR_NO_CHANGE
    base_preds.ptr_pred[2] = TARGET_PTR_ASSIST_OFFSET + int(ep.target_tank_assist_slot[2])

    rep = compute_gameplay_target_metrics([ep], [preds])
    assert rep.all.needless_switches == 0
    assert rep.all.wrong_rank_count == 0
    assert rep.all.wrong_rank_graded == 1
    # Only tick 2 (new choice) counts in helpers_on_tank_target; tick 1 is counted in stay!
    assert rep.helpers.helpers_on_tank_target_hits == 1
    assert rep.helpers.helpers_on_tank_target_total == 1
    assert rep.helpers.helpers_on_tank_stay_hits == 1
    assert rep.helpers.helpers_on_tank_stay_total == 1
    assert rep.helpers.helpers_on_tank_target_rate == pytest.approx(1.0)
    assert rep.helpers.assist_or_tank_direct_tp == 1
    assert rep.helpers.assist_or_tank_direct_support == 1
    assert rep.bars_passed is not None
    assert rep.bars_passed["wrong_rank"] is True
    assert rep.bars_passed["helpers_on_tank_target"] is True
    assert rep.bars_passed["missed_switches"] is True
    # Only 0.2 s of fighting (< 30 min) -> needless_switches is None; no clear choices -> None.
    assert rep.bars_passed["needless_switches"] is None
    assert rep.bars_passed["clear_choices"] is None
    assert rep.bars_passed["passed_all"] is None

    # Leaving a kept best-rank stay counts as a needless switch; wrong pick fails helpers bar.
    bad_preds = EpisodeActionPredictions.empty(3)
    bad_preds.ptr_valid[:] = True
    bad_preds.ptr_pred[0] = TARGET_PTR_NO_CHANGE
    bad_preds.ptr_pred[1] = TARGET_PTR_ENTITY_OFFSET + 0  # leaves mob_tank -> needless switch!
    bad_preds.ptr_pred[2] = TARGET_PTR_ENTITY_OFFSET + 0  # wrong mob (not tank's mob)
    bad_rep = compute_gameplay_target_metrics([ep], [bad_preds])
    assert bad_rep.all.needless_switches == 1
    assert bad_rep.all.fighting_ticks == 2
    assert bad_rep.all.fighting_seconds == pytest.approx(0.2)
    assert bad_rep.all.needless_switches_per_fighting_hour is None
    assert bad_rep.helpers.helpers_on_tank_target_rate == pytest.approx(0.0)
    assert bad_rep.bars_passed is not None
    assert bad_rep.bars_passed["needless_switches"] is None
    assert bad_rep.bars_passed["helpers_on_tank_target"] is False
    assert bad_rep.bars_passed["passed_all"] is False


def test_needless_switches_missed_tolerance_fighting_dt_and_legacy_exclusion() -> None:
    """Verify exact review rules: needless-switch nuances, ±5-tick miss, tick_ms dt, legacy excl."""
    raw_grp = make_group_obs(tick_ms=1000)
    mob_a = make_actor(
        spawn_id=801, revision=1, distance=10.0, hp_pct=80, in_melee_range=True, is_hitting_me=True
    )
    mob_b = make_actor(
        spawn_id=802,
        revision=1,
        distance=18.0,
        hp_pct=40,
        in_melee_range=False,
        is_hitting_me=True,
    )
    mob_calm = make_actor(
        spawn_id=803,
        revision=1,
        distance=12.0,
        hp_pct=100,
        is_hitting_me=False,
        goal_authorized=False,
    )

    # Build a 10-tick episode at 250 ms cadence (`tick_ms` diffs = 250 ms):
    # - Tick 0: idle camp with calm mob walking by (`auto_attack_on=False`, nobody hitting) -> NOT
    #   counted in fighting_seconds!
    # - Tick 1: MainTank has no target (`present_target_keeps=False`) and gt=NoChange (waiting) ->
    #   model predicting Select(mob_a) is NOT a needless switch.
    # - Tick 2: MainTank switches (Select mob_a) — model predicts it on tick 4 (+2 ticks <= 5) ->
    #   NOT a missed switch!
    # - Tick 3: MainTank keeps mob_a (`present_target_keeps=True`, gt=NoChange) — model re-selects
    #   mob_a (same target) -> NOT a needless switch!
    # - Tick 4: MainTank keeps mob_a — model switches to mob_b -> 1 needless switch!
    # - Tick 5: Legacy switch from kept mob_b to mob_a -> suppressed_legacy_kept_switches=1 and
    #   excluded from clear_choice_support and missed_switches!
    # - Tick 6..9: Helper Assist needless check: kept mob_a, gt=NoChange, tank is on mob_a ->
    #   model predicting Assist(tank) is NOT needless; on tick 8 tank is on mob_b -> Assist(tank)
    #   IS a needless switch (+1 -> total 2). Tick 9: gt=Clear with model NoChange (>5 ticks) ->
    #   1 missed switch!
    obs_idle = dataclasses.replace(
        _clean_solo_obs(role="MainTank", nearby=(mob_calm,), target=None, tick_ms=1000),
        self_state=dataclasses.replace(
            _clean_solo_obs(role="MainTank", nearby=(mob_calm,), target=None).self_state,
            auto_attack_on=False,
        ),
    )
    obs_wait = _clean_solo_obs(role="MainTank", nearby=(mob_a, mob_b), target=None, tick_ms=1250)
    obs_sw = _clean_solo_obs(role="MainTank", nearby=(mob_a, mob_b), target=None, tick_ms=1500)
    obs_keep_a = _clean_solo_obs(role="MainTank", nearby=(mob_a, mob_b), target=mob_a, tick_ms=1750)
    obs_keep_a2 = _clean_solo_obs(
        role="MainTank", nearby=(mob_a, mob_b), target=mob_a, tick_ms=2000
    )
    obs_legacy = _clean_solo_obs(role="MainTank", nearby=(mob_a, mob_b), target=mob_b, tick_ms=2250)
    obs_hlp_same = dataclasses.replace(
        raw_grp, tick_ms=2500, target=mob_a, nearby=(mob_a, mob_b), events=()
    )
    obs_hlp_unk = dataclasses.replace(
        raw_grp, tick_ms=2750, target=mob_a, nearby=(mob_a, mob_b), events=()
    )
    obs_hlp_diff = dataclasses.replace(
        raw_grp, tick_ms=3000, target=mob_a, nearby=(mob_a, mob_b), events=()
    )
    obs_clear = _clean_solo_obs(role="MainTank", nearby=(mob_a, mob_b), target=mob_a, tick_ms=3250)

    frames = [
        _frame(obs_idle, tick_id=0, target_action=None),
        _frame(obs_wait, tick_id=1, target_action=None),
        _frame(
            obs_sw, tick_id=2, target_action=TargetAction(kind="Select", spawn_id=801, revision=1)
        ),
        _frame(obs_keep_a, tick_id=3, target_action=None),
        _frame(obs_keep_a2, tick_id=4, target_action=None),
        _frame(
            obs_legacy,
            tick_id=5,
            target_action=TargetAction(kind="Select", spawn_id=801, revision=1),
        ),
        _frame(obs_hlp_same, tick_id=6, target_action=None),
        _frame(obs_hlp_unk, tick_id=7, target_action=None),
        _frame(obs_hlp_diff, tick_id=8, target_action=None),
        _frame(obs_clear, tick_id=9, target_action=TargetAction(kind="Clear")),
    ]
    tank_ids: list[int | None] = [None, None, None, None, None, None, 801, None, 802, None]
    cfg = BCTrainConfig(burn_in=0, train_len=10, device="cpu", use_bf16=False)
    ep = prepare_episode((0, 99, 1), frames, cfg, tank_target_spawn_ids=tank_ids)
    assert ep.target_tank_assist_slot is not None
    assist_ptr = TARGET_PTR_ASSIST_OFFSET + int(ep.target_tank_assist_slot[6])

    preds = EpisodeActionPredictions.empty(10)
    preds.ptr_valid[:] = True
    preds.ptr_pred[0] = TARGET_PTR_NO_CHANGE
    preds.ptr_pred[1] = TARGET_PTR_ENTITY_OFFSET + 0  # waiting (no kept target) -> NOT needless
    preds.ptr_pred[2] = TARGET_PTR_NO_CHANGE  # delayed switch (matched by tick 4? Wait: tick 1!)
    preds.ptr_pred[3] = TARGET_PTR_ENTITY_OFFSET + 0  # re-selecting cur_slot -> NOT needless
    preds.ptr_pred[4] = TARGET_PTR_ENTITY_OFFSET + 1  # leaves kept mob_a -> needless #1
    preds.ptr_pred[5] = TARGET_PTR_NO_CHANGE  # legacy kept switch ignored -> NOT missed, NOT clear
    preds.ptr_pred[6] = assist_ptr  # tank is on mob_a == cur_slot -> NOT needless
    preds.ptr_pred[7] = assist_ptr  # tank target unknown -> NOT needless
    preds.ptr_pred[8] = assist_ptr  # tank is on mob_b != cur_slot -> needless #2
    preds.ptr_pred[9] = TARGET_PTR_NO_CHANGE  # gt=Clear at tick 9; tick 8 Assist matches within ±5!

    rep = compute_gameplay_target_metrics([ep], [preds])
    # Tick 0 was idle (not in fight); ticks 1..9 are in fight at 250 ms each = 2.25 s!
    assert rep.all.fighting_ticks == 9
    assert rep.all.fighting_seconds == pytest.approx(2.25)
    assert rep.all.needless_switches == 2
    assert rep.all.suppressed_legacy_kept_switches == 1
    assert rep.all.suppressed_equal_flips == 0
    # Tick 2 gt=Select(mob_a) is clear_choice_support=1 (tick 5 legacy switch excluded!).
    assert rep.all.clear_choice_support == 1
    # Recorded Select(mob_a) at tick 2 matched by tick 1 -> missed=0!
    assert rep.all.graded_switches == 1
    assert rep.all.missed_switches == 0

    # Now predict NoChange everywhere: tick 2 recorded switch is missed (tick 5 legacy excluded!).
    noop_preds = EpisodeActionPredictions.empty(10)
    noop_preds.ptr_valid[:] = True
    rep_noop = compute_gameplay_target_metrics([ep], [noop_preds])
    assert rep_noop.all.graded_switches == 1
    assert rep_noop.all.missed_switches == 1


def test_recorded_new_rule_group_fight_passes_every_bar() -> None:
    """Self-check: recorded choices from a new-rule group fight pass EVERY bar (`passed_all`)."""
    raw_grp = make_group_obs(tick_ms=1000)
    grp_members = (
        GroupMemberObs(
            roster_index=0,
            name="",
            spawn_id=101,
            revision=2,
            class_id=1,
            hp_pct=95,
            pos=(10.0, 20.0, 0.0),
            distance=0.0,
            is_leader=True,
        ),
        GroupMemberObs(
            roster_index=1,
            name="",
            spawn_id=100,
            revision=1,
            class_id=9,
            hp_pct=95,
            pos=(10.0, 20.0, 0.0),
            distance=0.0,
            is_leader=False,
        ),
    )
    mob_pull = make_actor(spawn_id=901, revision=1, distance=25.0, hp_pct=100, is_hitting_me=False)
    mob_pull_helper = dataclasses.replace(mob_pull, goal_authorized=False)
    mob_grp = make_actor(
        spawn_id=901, revision=1, distance=8.0, hp_pct=80, hitting_group_member=100
    )
    mob_tank_hit = make_actor(
        spawn_id=902, revision=1, distance=6.0, hp_pct=100, is_hitting_me=True
    )
    mob_low = make_actor(
        spawn_id=901,
        revision=1,
        distance=12.0,
        hp_pct=40,
        in_melee_range=False,
        is_hitting_me=True,
    )
    mob_fresh = make_actor(
        spawn_id=902,
        revision=1,
        distance=6.0,
        hp_pct=100,
        in_melee_range=True,
        is_hitting_me=True,
    )
    tank_swing = AgentEvent(
        kind="CombatHit", attacker_id=101, defender_id=901, damage=20, is_melee=True
    )

    # MainTank episode:
    # - t=0: selects mob_pull before blow (idle pull)
    # - t=1: mob_grp hits helper (rank 0) while mob_tank_hit hits tank (rank 1) -> clear choice!
    # - t=2: keeps mob_low (40% HP, best_rank=1) even though fresh mob_fresh is closer!
    # - t=3: keeps mob_low
    tank_frames = [
        _frame(
            dataclasses.replace(
                _clean_solo_obs(role="MainTank", nearby=(mob_pull,), target=mob_pull, tick_ms=1000),
                self_state=dataclasses.replace(
                    _clean_solo_obs(role="MainTank", nearby=(mob_pull,)).self_state,
                    auto_attack_on=False,
                ),
                group=grp_members,
            ),
            agent_id=0,
            session_id=1,
            episode_id=1,
            tick_id=0,
            target_action=None,
        ),
        _frame(
            dataclasses.replace(
                _clean_solo_obs(
                    role="MainTank",
                    nearby=(mob_grp, mob_tank_hit),
                    target=None,
                    tick_ms=1100,
                ),
                group=grp_members,
            ),
            agent_id=0,
            session_id=1,
            episode_id=1,
            tick_id=1,
            target_action=TargetAction(kind="Select", spawn_id=901, revision=1),
        ),
        _frame(
            dataclasses.replace(
                _clean_solo_obs(
                    role="MainTank", nearby=(mob_low, mob_fresh), target=mob_low, tick_ms=1200
                ),
                group=grp_members,
            ),
            agent_id=0,
            session_id=1,
            episode_id=1,
            tick_id=2,
            target_action=None,
        ),
        _frame(
            dataclasses.replace(
                _clean_solo_obs(
                    role="MainTank", nearby=(mob_low, mob_fresh), target=mob_low, tick_ms=1300
                ),
                group=grp_members,
            ),
            agent_id=0,
            session_id=1,
            episode_id=1,
            tick_id=3,
            target_action=None,
        ),
    ]

    # MeleeDps helper episode:
    # - t=0: tank selected mob_pull, no blow yet -> helper waits (NoChange)
    # - t=1: tank lands melee swing (CombatHit) -> helper assists tank
    # - t=2: helper is now on mob_low (same as tank) -> stays (NoChange)
    # - t=3: helper stays on mob_low (NoChange)
    dps_frames = [
        _frame(
            dataclasses.replace(
                raw_grp,
                tick_ms=1000,
                self_state=dataclasses.replace(raw_grp.self_state, auto_attack_on=False),
                target=None,
                nearby=(mob_pull_helper,),
                group=grp_members,
                events=(),
            ),
            agent_id=1,
            session_id=2,
            episode_id=2,
            tick_id=0,
            target_action=None,
        ),
        _frame(
            dataclasses.replace(
                raw_grp,
                tick_ms=1100,
                target=None,
                nearby=(mob_grp, mob_tank_hit),
                group=grp_members,
                events=(tank_swing,),
            ),
            agent_id=1,
            session_id=2,
            episode_id=2,
            tick_id=1,
            target_action=TargetAction(kind="Assist", member_spawn_id=101, member_revision=2),
        ),
        _frame(
            dataclasses.replace(
                raw_grp,
                tick_ms=1200,
                target=mob_low,
                nearby=(mob_low, mob_fresh),
                group=grp_members,
                events=(),
            ),
            agent_id=1,
            session_id=2,
            episode_id=2,
            tick_id=2,
            target_action=None,
        ),
        _frame(
            dataclasses.replace(
                raw_grp,
                tick_ms=1300,
                target=mob_low,
                nearby=(mob_low, mob_fresh),
                group=grp_members,
                events=(),
            ),
            agent_id=1,
            session_id=2,
            episode_id=2,
            tick_id=3,
            target_action=None,
        ),
    ]

    cfg = BCTrainConfig(burn_in=0, train_len=4, device="cpu", use_bf16=False)
    ep_tank = prepare_episode((0, 1, 1), tank_frames, cfg)
    ep_dps = prepare_episode((1, 2, 2), dps_frames, cfg, tank_target_spawn_ids=[901, 901, 901, 901])

    # Feed recorded ground-truth choices directly as the model's predictions.
    eps = [ep_tank, ep_dps]
    recorded_preds = []
    for ep in eps:
        p = EpisodeActionPredictions.empty(ep.length)
        p.ptr_valid[:] = True
        p.ptr_pred[:] = ep.target_ptr
        recorded_preds.append(p)

    # Short fight (< 30 min): four testable bars pass; needless_switches & passed_all are None.
    rep_short = compute_gameplay_target_metrics(eps, recorded_preds)
    assert rep_short.all.wrong_rank_count == 0
    assert rep_short.all.wrong_rank_graded == 1
    assert rep_short.all.clear_choice_support == 1
    assert rep_short.all.clear_choice_recall == pytest.approx(1.0)
    assert rep_short.all.graded_switches == 2
    assert rep_short.all.missed_switches == 0
    assert rep_short.all.needless_switches == 0
    assert rep_short.helpers.helpers_on_tank_target_total == 1  # t=1 new choice only!
    assert rep_short.helpers.helpers_on_tank_stay_total == 2  # t=2,3 stays tracked separately
    assert rep_short.helpers.helpers_on_tank_target_rate == pytest.approx(1.0)
    assert rep_short.bars_passed == {
        "wrong_rank": True,
        "clear_choices": True,
        "helpers_on_tank_target": True,
        "missed_switches": True,
        "needless_switches": None,
        "passed_all": None,
    }

    # Combine enough fighting time (>= 30 min) across recordings -> EVERY bar passes (`passed_all`)!
    ep_tank_long = dataclasses.replace(
        ep_tank,
        target_tick_dt_ms=ep_tank.target_tick_dt_ms * 3000,  # 0.3s * 3000 = 900s
    )
    ep_dps_long = dataclasses.replace(
        ep_dps,
        target_tick_dt_ms=ep_dps.target_tick_dt_ms * 3000,  # 0.3s * 3000 = 900s -> 1800s!
    )
    rep = compute_gameplay_target_metrics([ep_tank_long, ep_dps_long], recorded_preds)
    assert rep.all.fighting_seconds == pytest.approx(1800.0)
    assert rep.bars_passed == {
        "wrong_rank": True,
        "clear_choices": True,
        "helpers_on_tank_target": True,
        "missed_switches": True,
        "needless_switches": True,
        "passed_all": True,
    }


def test_tank_target_timeline_sync_window_and_tie_preference() -> None:
    """Tank lookup syncs within 150ms, prefers earlier on tie, and returns None past 150ms."""
    mob1 = make_actor(spawn_id=701, revision=1, distance=10.0)
    mob2 = make_actor(spawn_id=702, revision=1, distance=10.0)
    f0 = _frame(_clean_solo_obs(role="MainTank", nearby=(mob1,), target=mob1), tick_id=0)
    f1 = _frame(_clean_solo_obs(role="MainTank", nearby=(mob2,), target=mob2), tick_id=1)
    times, spawns = build_tank_target_timeline([f0, f1], {0: 1000, 1: 1200})

    assert lookup_tank_target_spawn_id(times, spawns, 1007) == 701
    assert lookup_tank_target_spawn_id(times, spawns, 1100) == 701  # exact tie -> earlier sample
    assert lookup_tank_target_spawn_id(times, spawns, 1190) == 702
    assert lookup_tank_target_spawn_id(times, spawns, 1400) is None  # > 150 ms away


def test_recording_report_optional_tie_fields_and_validation(tmp_path: Path) -> None:
    """Optional `target_tie_rule_version` and `assists_requested` round-trip; legacy key ignored."""
    eq_path = tmp_path / "rec.eqtraj"
    eq_path.write_bytes(b"")

    # Legacy JSON without the new fields (or with obsolete confirmed_assist_steps) reads cleanly.
    legacy = {
        "frames": 10,
        "bytes": 100,
        "lost": 0,
        "error": None,
        "observation_revision": OBSERVATION_REVISION,
        "confirmed_assist_steps": 7,
    }
    recording_report_path(eq_path).write_text(json.dumps(legacy), encoding="utf-8")
    loaded_legacy = read_recording_report(eq_path)
    assert loaded_legacy is not None
    assert loaded_legacy.target_tie_rule_version is None
    assert loaded_legacy.assists_requested is None

    # New fields round-trip cleanly.
    rep = RecordingReport(
        frames=10,
        bytes=100,
        lost=0,
        error=None,
        observation_revision=OBSERVATION_REVISION,
        target_tie_rule_version=1,
        assists_requested=4,
    )
    write_recording_report(eq_path, rep)
    loaded = read_recording_report(eq_path)
    assert loaded == rep

    # Invalid values are rejected.
    with pytest.raises(ValueError, match="target_tie_rule_version"):
        RecordingReport(frames=1, bytes=1, lost=0, error=None, target_tie_rule_version=0)
    with pytest.raises(ValueError, match="assists_requested"):
        RecordingReport(frames=1, bytes=1, lost=0, error=None, assists_requested=-1)


def test_train_bc_writes_gameplay_target_metrics_and_warns_on_stay_worse_rank(
    tmp_path: Path,
    caplog: pytest.LogCaptureFixture,
) -> None:
    """End-to-end `train_bc` logs gameplay target metrics, tie audit, and worse-rank warning."""
    raw_grp = make_group_obs(tick_ms=1000)
    mob_grp_hit = make_actor(
        spawn_id=601, revision=1, distance=8.0, hp_pct=90, hitting_group_member=100
    )
    mob_far = make_actor(spawn_id=602, revision=1, distance=18.0, hp_pct=40, is_hitting_me=True)
    grp_members = (
        GroupMemberObs(
            roster_index=0,
            name="",
            spawn_id=101,
            revision=2,
            class_id=1,
            hp_pct=95,
            pos=(10.0, 20.0, 0.0),
            distance=0.0,
            is_leader=True,
        ),
        GroupMemberObs(
            roster_index=1,
            name="",
            spawn_id=100,
            revision=1,
            class_id=9,
            hp_pct=95,
            pos=(10.0, 20.0, 0.0),
            distance=0.0,
            is_leader=False,
        ),
    )

    frames: list[TrajectoryFrame] = []
    for t in range(10):
        # Slot 0: MainTank stays on mob_far (rank 1) while mob_grp_hit (rank 0) hits groupmate
        # -> triggers `stay_worse_rank_steps` audit warning on a tie-rule recording!
        tank_obs = dataclasses.replace(
            _clean_solo_obs(role="MainTank", nearby=(mob_grp_hit, mob_far), target=mob_far),
            tick_ms=1000 + t * 100,
            group=grp_members,
        )
        # Slot 1: MeleeDps stays on mob_far (best_rank=1, outside tie set) -> normal right stay.
        dps_obs = dataclasses.replace(
            raw_grp,
            tick_ms=1000 + t * 100,
            target=mob_far,
            nearby=(mob_grp_hit, mob_far),
            group=grp_members,
            events=(),
        )
        frames.append(_frame(tank_obs, agent_id=0, session_id=1, episode_id=1, tick_id=t))
        frames.append(_frame(dps_obs, agent_id=1, session_id=2, episode_id=2, tick_id=t))

    eq_path = tmp_path / "group.eqtraj"
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    n_written = write_eqtraj(eq_path, header, frames)
    write_recording_report(
        eq_path,
        RecordingReport(
            frames=n_written,
            bytes=eq_path.stat().st_size,
            lost=0,
            error=None,
            observation_revision=OBSERVATION_REVISION,
            target_tie_rule_version=1,
            assists_requested=4,
        ),
    )

    run_dir = tmp_path / "run"
    cfg = BCTrainConfig(
        burn_in=2,
        train_len=4,
        window_stride=4,
        batch_size=4,
        epochs=1,
        val_fraction=0.5,
        device="cpu",
        use_bf16=False,
        enable_tensorboard=False,
    )
    with caplog.at_level(logging.WARNING):
        res = train_bc([eq_path], run_dir, cfg)

    assert any("stay_worse_rank_steps" in r.message for r in caplog.records)
    assert res.best_val_metrics.gameplay_target_metrics is not None
    assert res.best_val_metrics.baseline_gameplay_target_metrics is not None
    summary_text = format_action_metrics_comparison(res.best_val_metrics)
    assert "target:gameplay" in summary_text

    cfg_json = json.loads((run_dir / "config.json").read_text(encoding="utf-8"))
    met_json = json.loads((run_dir / "metrics.json").read_text(encoding="utf-8"))
    assert cfg_json["dataset_files"][0]["target_tie_rule_version"] == 1
    assert cfg_json["dataset_files"][0]["assists_requested"] == 4
    assert met_json["target_tie_audit"]["reported_assists_requested"] == 4
    assert met_json["target_tie_audit"]["stay_worse_rank_steps"] == 10
    assert met_json["target_tie_audit"]["stay_best_rank_outside_tie_steps"] == 0
    assert met_json["best_val_metrics"]["gameplay_target_metrics"] is not None

    # CLI flag parses cleanly.
    args = build_arg_parser().parse_args(
        ["--dataset", str(eq_path), "--run-dir", str(run_dir), "--no-tie-set-loss"]
    )
    assert args.no_tie_set_loss is True
    assert TargetQualityBars() == DEFAULT_TARGET_QUALITY_BARS
    assert evaluate_target_quality_bars(
        res.best_val_metrics.gameplay_target_metrics.all,
        helpers=res.best_val_metrics.gameplay_target_metrics.helpers,
    )["wrong_rank"] in (True, False, None)


def test_empty_set_returns_none_for_wrong_rank_and_missed_switches() -> None:
    """Case 1: With zero graded choices and zero rule switches, every bar must be None."""
    obs = _clean_solo_obs(role="MeleeDps", nearby=(), target=None)
    cfg = BCTrainConfig(burn_in=0, train_len=1, device="cpu", use_bf16=False)
    ep = prepare_episode((0, 1, 1), [_frame(obs, tick_id=0)], cfg)
    preds = EpisodeActionPredictions.empty(1)
    preds.ptr_valid[:] = True

    rep = compute_gameplay_target_metrics([ep], [preds])
    assert rep.all.wrong_rank_graded == 0
    assert rep.all.graded_switches == 0
    assert rep.bars_passed == {
        "wrong_rank": None,
        "clear_choices": None,
        "helpers_on_tank_target": None,
        "missed_switches": None,
        "needless_switches": None,
        "passed_all": None,
    }


def test_missed_switches_baseline_is_compute_target_tie_set_for_runner() -> None:
    """Case 2: A model that never follows a runner must FAIL missed_switches against the rule."""
    cur = make_actor(
        spawn_id=1, revision=1, distance=5.0, hp_pct=80, in_melee_range=True, is_hitting_me=True
    )
    runner = make_actor(
        spawn_id=2,
        revision=1,
        distance=6.0,
        hp_pct=15,
        in_melee_range=False,
        is_hitting_me=False,
        pos=(16.0, 20.0, 0.0),
        vel=(3.0, 0.0, 0.0),
        goal_authorized=True,
        attackable=True,
    )
    frames = [
        _frame(
            _clean_solo_obs(
                role="MeleeDps", nearby=(cur, runner), target=cur, tick_ms=1000 + 100 * t
            ),
            tick_id=t,
            target_action=TargetAction(kind="Select", spawn_id=2, revision=1) if t == 1 else None,
        )
        for t in range(4)
    ]
    cfg = BCTrainConfig(burn_in=0, train_len=4, device="cpu", use_bf16=False)
    ep = prepare_episode((0, 1, 1), frames, cfg)
    assert ep.target_rule_ptr is not None
    assert ep.target_rule_ptr.tolist() == [TARGET_PTR_ENTITY_OFFSET + 1] * 4
    assert ep.baseline_preds is not None
    assert ep.baseline_preds.ptr_pred.tolist() == [TARGET_PTR_ENTITY_OFFSET + 1] * 4

    # Model never switches (`NoChange` on every tick) -> MUST fail missed_switches!
    still = EpisodeActionPredictions.empty(4)
    still.ptr_valid[:] = True
    rep_still = compute_gameplay_target_metrics([ep], [still])
    assert rep_still.all.graded_switches == 1
    assert rep_still.all.missed_switches == 1
    assert rep_still.bars_passed is not None
    assert rep_still.bars_passed["missed_switches"] is False
    assert rep_still.bars_passed["passed_all"] is False

    # Model follows the runner at tick 1 -> passes missed_switches and clear_choices!
    follows = EpisodeActionPredictions.empty(4)
    follows.ptr_valid[:] = True
    follows.ptr_pred[1] = TARGET_PTR_ENTITY_OFFSET + 1
    rep_ok = compute_gameplay_target_metrics([ep], [follows])
    assert rep_ok.all.missed_switches == 0
    assert rep_ok.bars_passed is not None
    assert rep_ok.bars_passed["missed_switches"] is True
    assert rep_ok.bars_passed["clear_choices"] is True


def test_old_rule_recording_suppressed_from_loss_and_graded_against_rule_anchor() -> None:
    """Case 3: Old-rule Select outside tie set is left out of loss & graded by rule's anchor."""
    near = make_actor(
        spawn_id=3, revision=1, distance=4.0, hp_pct=100, in_melee_range=True, is_hitting_me=True
    )
    low = make_actor(
        spawn_id=4, revision=1, distance=5.0, hp_pct=30, in_melee_range=True, is_hitting_me=True
    )
    frame = _frame(
        _clean_solo_obs(role="Solo", nearby=(near, low), target=None),
        tick_id=0,
        target_action=TargetAction(kind="Select", spawn_id=3, revision=1),
    )
    cfg = BCTrainConfig(burn_in=0, train_len=1, device="cpu", use_bf16=False)
    ep = prepare_episode((0, 1, 1), [frame], cfg)

    # Recorded choice `near` (slot 0) is outside tie set `{1}` -> suppressed from target loss!
    assert ep.target_loss_suppressed is not None and bool(ep.target_loss_suppressed[0])
    assert ep.target_outside_tie_set is not None and bool(ep.target_outside_tie_set[0])
    batch = collate_windows([ep], [(0, 0)], burn_in=0, train_len=1)
    model = TacticalPolicyNet()
    _, st = compute_bc_chunk_loss(model, batch, cfg)
    assert st["total"]["target_ptr"] == 0  # old choice not taught
    assert st["total"]["locomotion_mode"] == 1  # other heads stay supervised

    # Model copying the old choice (`near`, slot 0) FAILS clear_choices (0/1).
    old_pred = EpisodeActionPredictions.empty(1)
    old_pred.ptr_valid[:] = True
    old_pred.ptr_pred[0] = TARGET_PTR_ENTITY_OFFSET + 0
    rep_old = compute_gameplay_target_metrics([ep], [old_pred])
    assert rep_old.all.clear_choice_tp == 0
    assert rep_old.all.clear_choice_support == 1
    assert rep_old.all.suppressed_outside_tie_choices == 1
    assert rep_old.all.graded_switches == 0
    assert rep_old.bars_passed is not None
    assert rep_old.bars_passed["clear_choices"] is False
    assert rep_old.bars_passed["missed_switches"] is None
    assert rep_old.bars_passed["passed_all"] is False

    # Model choosing the rule's anchor (`low`, slot 1) PASSES clear_choices (1/1), while
    # missed_switches is None because the only recorded switch was outside the tie set.
    tie = compute_target_tie_set(frame.obs, [near, low])
    assert tie.anchor_slot == 1
    right_pred = EpisodeActionPredictions.empty(1)
    right_pred.ptr_valid[:] = True
    right_pred.ptr_pred[0] = TARGET_PTR_ENTITY_OFFSET + tie.anchor_slot
    rep_right = compute_gameplay_target_metrics([ep], [right_pred])
    assert rep_right.all.clear_choice_tp == 1
    assert rep_right.all.clear_choice_support == 1
    assert rep_right.all.graded_switches == 0
    assert rep_right.bars_passed is not None
    assert rep_right.bars_passed["clear_choices"] is True
    assert rep_right.bars_passed["wrong_rank"] is True
    assert rep_right.bars_passed["missed_switches"] is None


def test_helpers_on_tank_excludes_kept_own_target_and_counts_only_new_choices() -> None:
    """Case 4: Helper keeping its own best-rank target isn't penalized; stays never dilute rate."""
    raw_grp = make_group_obs(tick_ms=1000)
    a1 = make_actor(
        spawn_id=11,
        revision=1,
        distance=5.0,
        hp_pct=40,
        in_melee_range=True,
        hitting_group_member=100,
    )
    a2 = make_actor(
        spawn_id=12,
        revision=1,
        distance=6.0,
        hp_pct=100,
        in_melee_range=True,
        hitting_group_member=100,
    )
    cfg = BCTrainConfig(burn_in=0, train_len=6, device="cpu", use_bf16=False)

    # Part A: Helper already has a1 (best rank), tank switches to a2. Rule demands keeping a1!
    frames_keep = [
        _frame(
            dataclasses.replace(
                raw_grp, tick_ms=1000 + 100 * t, target=a1, nearby=(a1, a2), events=()
            ),
            tick_id=t,
        )
        for t in range(6)
    ]
    ep_keep = prepare_episode((0, 1, 1), frames_keep, cfg, tank_target_spawn_ids=[12] * 6)
    stay_pred = EpisodeActionPredictions.empty(6)
    stay_pred.ptr_valid[:] = True
    rep_keep = compute_gameplay_target_metrics([ep_keep], [stay_pred])
    assert rep_keep.helpers.helpers_on_tank_target_total == 0
    assert rep_keep.helpers.helpers_on_tank_target_rate is None
    assert rep_keep.bars_passed is not None
    assert rep_keep.bars_passed["helpers_on_tank_target"] is None
    assert rep_keep.bars_passed["passed_all"] is None

    # Part B: 1 new choice where helper sees tank swing at a2 (`rule_anchor_slot == tank_slot`),
    # followed by 20 stay ticks on tank's a2. A model that NEVER acts must FAIL with 0/1!
    tank_swing_a2 = AgentEvent(
        kind="CombatHit", attacker_id=101, defender_id=12, damage=20, is_melee=True
    )
    frames_mix = [
        _frame(
            dataclasses.replace(
                raw_grp, tick_ms=1000, target=None, nearby=(a1, a2), events=(tank_swing_a2,)
            ),
            tick_id=0,
            target_action=TargetAction(kind="Assist", member_spawn_id=101, member_revision=2),
        )
    ] + [
        _frame(
            dataclasses.replace(
                raw_grp, tick_ms=1000 + 100 * t, target=a2, nearby=(a1, a2), events=()
            ),
            tick_id=t,
        )
        for t in range(1, 21)
    ]
    ep_mix = prepare_episode((0, 2, 1), frames_mix, cfg, tank_target_spawn_ids=[12] * 21)
    still_mix = EpisodeActionPredictions.empty(21)
    still_mix.ptr_valid[:] = True
    rep_still = compute_gameplay_target_metrics([ep_mix], [still_mix])
    assert rep_still.helpers.helpers_on_tank_target_hits == 0
    assert rep_still.helpers.helpers_on_tank_target_total == 1
    assert rep_still.helpers.helpers_on_tank_stay_hits == 20
    assert rep_still.helpers.helpers_on_tank_stay_total == 20
    assert rep_still.bars_passed is not None
    assert rep_still.bars_passed["helpers_on_tank_target"] is False
    assert rep_still.bars_passed["passed_all"] is False


def test_needless_switches_fight_only_and_30_minute_minimum() -> None:
    """Case 5: Count needless switches inside fights only, and return None below 30 min."""
    calm = make_actor(spawn_id=21, revision=1, distance=9.0, hp_pct=100, is_hitting_me=False)
    calm2 = make_actor(spawn_id=22, revision=1, distance=9.0, hp_pct=100, is_hitting_me=False)
    frames = []
    for t in range(6):
        base = _clean_solo_obs(
            role="MainTank", nearby=(calm, calm2), target=calm, tick_ms=1000 + 100 * t
        )
        frames.append(
            _frame(
                dataclasses.replace(
                    base, self_state=dataclasses.replace(base.self_state, auto_attack_on=(t == 5))
                ),
                tick_id=t,
            )
        )
    cfg = BCTrainConfig(burn_in=0, train_len=6, device="cpu", use_bf16=False)
    ep = prepare_episode((0, 1, 1), frames, cfg)
    pred = EpisodeActionPredictions.empty(6)
    pred.ptr_valid[:] = True
    pred.ptr_pred[1] = TARGET_PTR_ENTITY_OFFSET + 1  # switch OUTSIDE fight (t=1)!

    rep = compute_gameplay_target_metrics([ep], [pred])
    assert rep.all.needless_switches == 0
    assert rep.all.fighting_seconds == pytest.approx(0.1)
    assert rep.all.needless_switches_per_fighting_hour is None
    assert rep.bars_passed is not None
    assert rep.bars_passed["needless_switches"] is None

    # Exact 30-minute boundary (1800.0 s):
    # 1799.9 s fighting with 1 in-fight switch -> still None!
    ep_short = dataclasses.replace(
        ep,
        target_tick_dt_ms=ep.target_tick_dt_ms * 17999,  # 100ms * 17999 = 1799.9s at t=5
    )
    pred_infight = EpisodeActionPredictions.empty(6)
    pred_infight.ptr_valid[:] = True
    pred_infight.ptr_pred[5] = TARGET_PTR_ENTITY_OFFSET + 1  # switch INSIDE fight (t=5)
    rep_below = compute_gameplay_target_metrics([ep_short], [pred_infight])
    assert rep_below.all.needless_switches == 1
    assert rep_below.all.fighting_seconds == pytest.approx(1799.9)
    assert rep_below.all.needless_switches_per_fighting_hour is None
    assert rep_below.bars_passed is not None
    assert rep_below.bars_passed["needless_switches"] is None

    # 1800.0 s fighting with 1 in-fight switch -> 2.0/hr -> True!
    ep_exact = dataclasses.replace(
        ep,
        target_tick_dt_ms=ep.target_tick_dt_ms * 18000,  # 100ms * 18000 = 1800.0s at t=5
    )
    rep_at = compute_gameplay_target_metrics([ep_exact], [pred_infight])
    assert rep_at.all.fighting_seconds == pytest.approx(1800.0)
    assert rep_at.all.needless_switches_per_fighting_hour == pytest.approx(2.0)
    assert rep_at.bars_passed is not None
    assert rep_at.bars_passed["needless_switches"] is True

    # 1800.0 s fighting with 2 in-fight switches (two 900s halves) -> 4.0/hr -> False!
    ep_half = dataclasses.replace(ep, target_tick_dt_ms=ep.target_tick_dt_ms * 9000)
    rep_over = compute_gameplay_target_metrics([ep_half, ep_half], [pred_infight, pred_infight])
    assert rep_over.all.needless_switches == 2
    assert rep_over.all.fighting_seconds == pytest.approx(1800.0)
    assert rep_over.all.needless_switches_per_fighting_hour == pytest.approx(4.0)
    assert rep_over.bars_passed is not None
    assert rep_over.bars_passed["needless_switches"] is False


def test_entity_list_overflow_omits_unobserved_rule_choice_from_loss_and_grading() -> None:
    """When >24 nearby mobs cause heuristic.rs to pick beyond ordered_entities, omit the tick."""
    # 24 closer mobs hitting me (rank 1 for MainTank), plus a 25th farther mob hitting a group
    # member (rank 0 for MainTank -> picked by heuristic.rs, invisible to the 24-slot model!).
    visible_24 = tuple(
        make_actor(
            spawn_id=1000 + i,
            revision=1,
            distance=5.0 + 0.2 * i,
            hp_pct=90,
            in_melee_range=True,
            is_hitting_me=True,
        )
        for i in range(24)
    )
    unseen_urgent = make_actor(
        spawn_id=2000,
        revision=1,
        distance=45.0,
        hp_pct=90,
        in_melee_range=False,
        hitting_group_member=100,
    )
    unseen_calm = make_actor(
        spawn_id=2001,
        revision=1,
        distance=45.0,
        hp_pct=100,
        in_melee_range=False,
        is_hitting_me=False,
    )

    obs_overflow = _clean_solo_obs(
        role="MainTank", nearby=(*visible_24, unseen_urgent), target=None, tick_ms=1000
    )
    obs_ok = _clean_solo_obs(
        role="MainTank", nearby=(*visible_24, unseen_calm), target=None, tick_ms=1100
    )
    assert rule_picks_outside_entities(obs_overflow, visible_24) is True
    assert rule_picks_outside_entities(obs_ok, visible_24) is False

    # Tick 0: overflow (rule picks unseen #25) -> omitted from target loss AND grading!
    # Tick 1: #25 is calm (rule picks visible #0) -> taught and graded normally!
    frames = [
        _frame(
            obs_overflow,
            tick_id=0,
            target_action=TargetAction(kind="Select", spawn_id=1000, revision=1),
        ),
        _frame(
            obs_ok,
            tick_id=1,
            target_action=TargetAction(kind="Select", spawn_id=1000, revision=1),
        ),
    ]
    cfg = BCTrainConfig(burn_in=0, train_len=2, device="cpu", use_bf16=False)
    ep = prepare_episode((0, 1, 1), frames, cfg)
    assert ep.target_outside_entity_list is not None
    assert ep.target_outside_entity_list.tolist() == [True, False]
    assert ep.target_loss_suppressed is not None
    assert ep.target_loss_suppressed.tolist() == [True, False]

    batch = collate_windows([ep], [(0, 0)], burn_in=0, train_len=2)
    model = TacticalPolicyNet()
    _, st = compute_bc_chunk_loss(model, batch, cfg)
    assert st["total"]["target_ptr"] == 1  # only tick 1 taught, tick 0 omitted!

    # Model picks a wrong-rank/calm target? On tick 0 (omitted), even a bad pick or NoChange is
    # excluded from grading; tick 1 is graded normally.
    preds = EpisodeActionPredictions.empty(2)
    preds.ptr_valid[:] = True
    preds.ptr_pred[0] = TARGET_PTR_NO_CHANGE
    preds.ptr_pred[1] = TARGET_PTR_ENTITY_OFFSET + 0
    rep = compute_gameplay_target_metrics([ep], [preds])
    assert rep.all.unobservable_target_ticks == 1
    assert rep.all.wrong_rank_graded == 1
    assert rep.all.wrong_rank_count == 0
    assert rep.all.graded_switches == 1
    assert rep.all.missed_switches == 0


def test_helper_tank_changed_target_without_swing_excluded_from_helper_bar() -> None:
    """When tank switched target without swinging while another mob hits tank, don't count miss."""
    raw_grp = make_group_obs(tick_ms=1000)
    # mob_on_tank (841) is hitting tank (101); mob_on_helper (844) is hitting helper, and tank
    # already switched its target bar to 844 without landing a melee hit yet.
    mob_on_tank = make_actor(
        spawn_id=841,
        revision=1,
        distance=5.2,
        hp_pct=96,
        in_melee_range=True,
        hitting_group_member=101,
    )
    mob_on_helper = make_actor(
        spawn_id=844,
        revision=1,
        distance=5.2,
        hp_pct=100,
        in_melee_range=True,
        is_hitting_me=True,
    )
    obs = dataclasses.replace(raw_grp, target=None, nearby=(mob_on_tank, mob_on_helper), events=())
    frame = _frame(
        obs, tick_id=0, target_action=TargetAction(kind="Select", spawn_id=841, revision=1)
    )
    cfg = BCTrainConfig(burn_in=0, train_len=1, device="cpu", use_bf16=False)
    ep = prepare_episode((2, 1, 1), [frame], cfg, tank_target_spawn_ids=[844])
    assert ep.target_rule_anchor_slot is not None and int(ep.target_rule_anchor_slot[0]) == 0
    assert ep.target_tank_entity_slot is not None and int(ep.target_tank_entity_slot[0]) == 1

    # Recorded choice follows helper's own rule (Select 841) -> NOT counted against helper bar!
    preds = EpisodeActionPredictions.empty(1)
    preds.ptr_valid[:] = True
    preds.ptr_pred[:] = ep.target_ptr
    rep = compute_gameplay_target_metrics([ep], [preds])
    assert rep.helpers.helpers_on_tank_target_total == 0
    assert rep.helpers.helpers_on_tank_target_rate is None
    assert rep.bars_passed is not None
    assert rep.bars_passed["helpers_on_tank_target"] is None
    assert rep.bars_passed["clear_choices"] is True


def test_helper_waiting_for_assist_timeout_while_rule_flips_not_missed() -> None:
    """While helper waits on silent /assist to time out, transient rule flips aren't misses."""
    raw_grp = make_group_obs(tick_ms=1000)
    mob_a = make_actor(
        spawn_id=850,
        revision=1,
        distance=10.4,
        hp_pct=100,
        in_melee_range=True,
        hitting_group_member=101,
    )
    mob_b = make_actor(
        spawn_id=851,
        revision=1,
        distance=9.4,
        hp_pct=100,
        in_melee_range=True,
        hitting_group_member=101,
    )
    # t=0: helper sends Assist(101) and waits 20 ticks for timeout (t=1..20, gt=None).
    # At t=6, a brief tank swing on mob_b flips stateless compute_target_tie_set 850 -> 851 -> 850.
    # At t=21, Assist times out -> Clear; at t=22, helper emits Select(850).
    swing_b = AgentEvent(
        kind="CombatHit", attacker_id=101, defender_id=851, damage=12, is_melee=True
    )
    frames: list[TrajectoryFrame] = []
    for t in range(23):
        evs = (swing_b,) if t == 6 else ()
        if t == 0:
            act: TargetAction | None = TargetAction(
                kind="Assist", member_spawn_id=101, member_revision=2
            )
        elif t == 21:
            act = TargetAction(kind="Clear")
        elif t == 22:
            act = TargetAction(kind="Select", spawn_id=850, revision=1)
        else:
            act = None
        obs = dataclasses.replace(
            raw_grp,
            tick_ms=1000 + 100 * t,
            target=None,
            nearby=(mob_a, mob_b),
            events=evs,
        )
        frames.append(_frame(obs, tick_id=t, target_action=act))

    cfg = BCTrainConfig(burn_in=0, train_len=23, device="cpu", use_bf16=False)
    ep = prepare_episode((2, 2, 1), frames, cfg, tank_target_spawn_ids=[850] * 23)
    preds = EpisodeActionPredictions.empty(23)
    preds.ptr_valid[:] = True
    preds.ptr_pred[:] = ep.target_ptr

    rep = compute_gameplay_target_metrics([ep], [preds])
    assert rep.all.graded_switches == 2  # t=0 Assist and t=22 Select (not t=6..7 flips or Clear)
    assert rep.all.missed_switches == 0
    assert rep.bars_passed is not None
    assert rep.bars_passed["missed_switches"] is True


def test_a_recorded_switch_to_a_runner_is_missed_by_clear_assist_or_another_creature() -> None:
    """Only going to the creature the rule wants answers a recorded switch."""
    group = make_group_obs(tick_ms=1000)
    own = make_actor(
        spawn_id=860,
        revision=1,
        distance=5.0,
        hp_pct=60,
        in_melee_range=True,
        hitting_group_member=101,
    )
    runner = make_actor(
        spawn_id=861,
        revision=1,
        distance=6.0,
        hp_pct=15,
        in_melee_range=False,
        pos=(16.0, 20.0, 0.0),
        vel=(3.0, 0.0, 0.0),
    )
    third = make_actor(
        spawn_id=862,
        revision=1,
        distance=7.0,
        hp_pct=90,
        in_melee_range=True,
        hitting_group_member=101,
    )
    frames = [
        _frame(
            dataclasses.replace(
                group,
                tick_ms=1000 + 100 * t,
                target=own,
                nearby=(own, runner, third),
                events=(),
            ),
            tick_id=t,
            target_action=TargetAction(kind="Select", spawn_id=861, revision=1) if t == 6 else None,
        )
        for t in range(12)
    ]
    cfg = BCTrainConfig(burn_in=0, train_len=12, device="cpu", use_bf16=False)
    ep = prepare_episode((2, 3, 1), frames, cfg, tank_target_spawn_ids=[860] * 12)
    to_runner = int(ep.target_ptr[6])
    assert ep.target_tank_assist_slot is not None
    assist = TARGET_PTR_ASSIST_OFFSET + int(ep.target_tank_assist_slot[6])
    for pick, tick, missed in (
        (to_runner, 6, 0),
        (to_runner, 11, 0),
        (TARGET_PTR_NO_CHANGE, 6, 1),
        (TARGET_PTR_CLEAR, 6, 1),
        (assist, 6, 1),
        (to_runner + 1, 6, 1),
    ):
        preds = EpisodeActionPredictions.empty(12)
        preds.ptr_valid[:] = True
        preds.ptr_pred[tick] = pick
        rep = compute_gameplay_target_metrics([ep], [preds])
        assert (rep.all.graded_switches, rep.all.missed_switches) == (1, missed), pick
        assert rep.bars_passed is not None
        assert rep.bars_passed["missed_switches"] is (missed == 0)


def _helper_member(roster_index: int, spawn_id: int, revision: int = 3) -> GroupMemberObs:
    return GroupMemberObs(
        roster_index=roster_index,
        name="",
        class_id=7,
        spawn_id=spawn_id,
        revision=revision,
        hp_pct=100,
        distance=5.0,
        pos=(10.0 + float(roster_index), 20.0, 0.0),
        is_leader=False,
    )


def _tank_focus_obs(
    *,
    tick_ms: int,
    target: ActorObs | None,
    nearby: tuple[ActorObs, ...],
    events: tuple[AgentEvent, ...] = (),
    group: tuple[GroupMemberObs, ...] | None = None,
    role: str = "MainTank",
) -> AgentObservation:
    raw = make_solo_obs(tick_ms=tick_ms)
    default_group = (_helper_member(0, 107, 3), _helper_member(1, 108, 3))
    return dataclasses.replace(
        raw,
        goal=GoalDirective(
            kind="HoldCamp",
            x=10.0,
            y=20.0,
            z=0.0,
            radius=50.0,
            role=role,  # type: ignore[arg-type]
            camp_filter=CampFilter(allow_neutral=False),
        ),
        self_state=dataclasses.replace(
            raw.self_state,
            spawn_id=20,
            pos=(10.0, 20.0, 0.0),
            vel=(0.0, 0.0, 0.0),
            auto_attack_on=True,
        ),
        target=target,
        nearby=nearby,
        group=default_group if group is None else group,
        events=events,
    )


def _melee_hit(attacker_id: int, defender_id: int, *, damage: int = 1) -> AgentEvent:
    return AgentEvent(
        kind="CombatHit",
        attacker_id=attacker_id,
        defender_id=defender_id,
        damage=damage,
        is_melee=True,
    )


@pytest.mark.parametrize("restart", [None, "melee", "spell"])
def test_shield_returns_do_not_restart_tank_quiet_time(restart: str | None) -> None:
    tank = make_actor(spawn_id=91, hp_pct=80, is_hitting_me=True)
    other = make_actor(spawn_id=92, hp_pct=40, is_hitting_me=True)
    swing = _melee_hit(107, 92)
    spell = dataclasses.replace(_melee_hit(92, 107, damage=3), is_melee=False)
    plain = spell.to_wire()
    assert isinstance(plain, dict) and "is_damage_shield" not in plain["CombatHit"]
    raw = {"CombatHit": {**plain["CombatHit"], "is_damage_shield": True}}
    shield = AgentEvent.from_wire(raw)
    focus = TankFocus()

    def stays(ms: int, *events: AgentEvent) -> bool:
        obs = _tank_focus_obs(tick_ms=ms, target=tank, nearby=(tank, other), events=events)
        focus.observe(obs)
        tie = compute_target_tie_set(
            obs, (tank, other), target_tie_rule_version=3, tank_focus=focus
        )
        return tie.present_target_keeps

    assert stays(0, _melee_hit(91, 107), swing, shield)
    extra = () if restart is None else (spell if restart == "spell" else _melee_hit(92, 107),)
    assert stays(1_999, swing, shield, *extra)
    assert stays(2_000, swing, shield) == (restart is not None)
    if restart:
        assert stays(3_998, swing, shield)
        assert not stays(3_999, swing, shield)
    assert shield.to_wire() == raw
    assert AgentEvent.from_wire(plain) == spell


def test_version_2_tank_rejoin_quiet_window_and_five_second_swing_memory() -> None:
    """Version 2 lets MainTank rejoin a helper's weaker enemy after 2 s quiet (5 s swings)."""
    mob_tank = make_actor(
        spawn_id=91, revision=12, distance=4.0, hp_pct=80, in_melee_range=True, is_hitting_me=True
    )
    mob_help = make_actor(
        spawn_id=92, revision=12, distance=6.0, hp_pct=40, in_melee_range=False, is_hitting_me=True
    )
    mob_add_on_helper = dataclasses.replace(mob_tank, is_hitting_me=False, hitting_group_member=108)

    focus = TankFocus()
    # Tick 0 (t=1000): add hits helper 108 while helper 107 swings at 92; tank is on 91.
    obs0 = _tank_focus_obs(
        tick_ms=1_000,
        target=mob_add_on_helper,
        nearby=(mob_add_on_helper, mob_help),
        events=(_melee_hit(91, 108, damage=10), _melee_hit(107, 92, damage=5)),
    )
    focus.observe(obs0)
    tie0 = compute_target_tie_set(
        obs0, (mob_add_on_helper, mob_help), target_tie_rule_version=2, tank_focus=focus
    )
    assert tie0.present_target_keeps  # Protecting helper (rank 0) stays on 91.

    # Tick 1 (t=2999): add now hits tank, but only 1999 ms elapsed since hit on helper -> stays!
    obs1 = _tank_focus_obs(tick_ms=2_999, target=mob_tank, nearby=(mob_tank, mob_help))
    focus.observe(obs1)
    tie1 = compute_target_tie_set(
        obs1, (mob_tank, mob_help), target_tie_rule_version=2, tank_focus=focus
    )
    assert tie1.present_target_keeps

    # Tick 2 (t=3000): exactly 2000 ms quiet, swing from t=1000 still < 5000 ms -> rejoin 92!
    # Note mob_help is NOT in melee reach, yet Version 2 still picks it (no melee-reach filter).
    obs2 = _tank_focus_obs(tick_ms=3_000, target=mob_tank, nearby=(mob_tank, mob_help))
    focus.observe(obs2)
    tie2 = compute_target_tie_set(
        obs2, (mob_tank, mob_help), target_tie_rule_version=2, tank_focus=focus
    )
    assert not tie2.present_target_keeps
    assert tie2.tie_slots == (1,)
    assert tie2.anchor_slot == 1

    # Same exact observation under Version 1 (and None) MUST still keep 91!
    tie2_v1 = compute_target_tie_set(
        obs2, (mob_tank, mob_help), target_tie_rule_version=1, tank_focus=focus
    )
    tie2_none = compute_target_tie_set(
        obs2, (mob_tank, mob_help), target_tie_rule_version=None, tank_focus=focus
    )
    assert tie2_v1.present_target_keeps
    assert tie2_none.present_target_keeps

    # Helper 108 swings at tank's current target 91 -> keeps tank on 91 for 4999 ms, then expires.
    focus_hold = TankFocus()
    obs_h0 = _tank_focus_obs(
        tick_ms=1_000,
        target=mob_tank,
        nearby=(mob_tank, mob_help),
        events=(_melee_hit(108, 91),),
    )
    focus_hold.observe(obs_h0)
    assert compute_target_tie_set(
        obs_h0, (mob_tank, mob_help), target_tie_rule_version=2, tank_focus=focus_hold
    ).present_target_keeps

    obs_h1 = _tank_focus_obs(
        tick_ms=5_999,
        target=mob_tank,
        nearby=(mob_tank, mob_help),
        events=(_melee_hit(107, 92),),
    )
    focus_hold.observe(obs_h1)
    assert compute_target_tie_set(
        obs_h1, (mob_tank, mob_help), target_tie_rule_version=2, tank_focus=focus_hold
    ).present_target_keeps

    obs_h2 = _tank_focus_obs(tick_ms=6_000, target=mob_tank, nearby=(mob_tank, mob_help))
    focus_hold.observe(obs_h2)
    tie_h2 = compute_target_tie_set(
        obs_h2, (mob_tank, mob_help), target_tie_rule_version=2, tank_focus=focus_hold
    )
    assert not tie_h2.present_target_keeps
    assert tie_h2.tie_slots == (1,)


def test_version_2_health_threshold_split_helpers_miss_and_resets() -> None:
    """Verify >5 HP gap, split-helper tie set, 0-dmg miss, departed attacker, and overflow."""
    for cur_hp, other_hp, should_switch in (
        (80, 74, True),
        (80, 75, False),
        (80, 90, False),
        (80, None, False),
        (None, 40, False),
    ):
        cur = make_actor(spawn_id=91, revision=12, distance=4.0, hp_pct=cur_hp, is_hitting_me=True)
        oth = make_actor(
            spawn_id=92, revision=12, distance=6.0, hp_pct=other_hp, is_hitting_me=True
        )
        obs = _tank_focus_obs(
            tick_ms=1_000, target=cur, nearby=(cur, oth), events=(_melee_hit(108, 92, damage=0),)
        )
        focus = TankFocus()
        focus.observe(obs)
        tie = compute_target_tie_set(obs, (cur, oth), target_tie_rule_version=2, tank_focus=focus)
        assert (not tie.present_target_keeps) is should_switch, (cur_hp, other_hp)

    # Split helpers: 92 (40 HP, 4.0u, out of reach) vs 93 (45 HP, 5.5u, in reach) -> within +5 HP
    # and +2.0u, so BOTH belong to the Version 2 tie set with lowest ID 92 as anchor.
    # A 93 at 46 HP (>+5 HP) loses to 92 alone even when closer and in melee reach!
    cur = make_actor(spawn_id=91, revision=12, distance=4.0, hp_pct=80, is_hitting_me=True)
    h92 = make_actor(
        spawn_id=92, revision=12, distance=4.0, hp_pct=40, in_melee_range=False, is_hitting_me=True
    )
    h93_tied = make_actor(
        spawn_id=93, revision=12, distance=5.5, hp_pct=45, in_melee_range=True, is_hitting_me=True
    )
    obs_split = _tank_focus_obs(
        tick_ms=1_000,
        target=cur,
        nearby=(cur, h92, h93_tied),
        events=(_melee_hit(108, 92), _melee_hit(107, 93)),
    )
    f_split = TankFocus()
    f_split.observe(obs_split)
    tie_split = compute_target_tie_set(
        obs_split, (cur, h92, h93_tied), target_tie_rule_version=2, tank_focus=f_split
    )
    assert not tie_split.present_target_keeps
    assert tie_split.tie_slots == (1, 2)
    assert tie_split.anchor_slot == 1

    h93_higher = dataclasses.replace(h93_tied, hp_pct=46, distance=1.0)
    obs_clear = _tank_focus_obs(
        tick_ms=1_000,
        target=cur,
        nearby=(cur, h92, h93_higher),
        events=(_melee_hit(108, 92), _melee_hit(107, 93)),
    )
    f_clear = TankFocus()
    f_clear.observe(obs_clear)
    tie_clear = compute_target_tie_set(
        obs_clear, (cur, h92, h93_higher), target_tie_rule_version=2, tank_focus=f_clear
    )
    assert not tie_clear.present_target_keeps
    assert tie_clear.tie_slots == (1,)
    assert tie_clear.anchor_slot == 1

    # Departed attacker clears `attacks` immediately; switch to unseen target clears old swing.
    h93_att = make_actor(spawn_id=93, revision=12, distance=5.0, hp_pct=90, is_hitting_me=True)
    f_dep = TankFocus()
    obs_d0 = _tank_focus_obs(
        tick_ms=1_000,
        target=cur,
        nearby=(cur, h92, h93_att),
        events=(_melee_hit(108, 92), _melee_hit(93, 107, damage=5)),
    )
    f_dep.observe(obs_d0)
    assert compute_target_tie_set(
        obs_d0, (cur, h92, h93_att), target_tie_rule_version=2, tank_focus=f_dep
    ).present_target_keeps
    obs_d1 = _tank_focus_obs(tick_ms=1_100, target=cur, nearby=(cur, h92))
    f_dep.observe(obs_d1)
    assert not compute_target_tie_set(
        obs_d1, (cur, h92), target_tie_rule_version=2, tank_focus=f_dep
    ).present_target_keeps
    # Helper 108 swings at an unseen NPC 999 -> supersedes previous swing on 92!
    obs_d2 = _tank_focus_obs(
        tick_ms=1_200, target=cur, nearby=(cur, h92), events=(_melee_hit(108, 999),)
    )
    f_dep.observe(obs_d2)
    assert compute_target_tie_set(
        obs_d2, (cur, h92), target_tie_rule_version=2, tank_focus=f_dep
    ).present_target_keeps

    # Unobservable helper target beyond the visible entity slice sets `outside_entity_list=True`.
    obs_overflow = _tank_focus_obs(
        tick_ms=1_000, target=cur, nearby=(cur, h92), events=(_melee_hit(108, 92),)
    )
    f_ov = TankFocus()
    f_ov.observe(obs_overflow)
    assert rule_picks_outside_entities(
        obs_overflow, (cur,), target_tie_rule_version=2, tank_focus=f_ov
    )
    assert not rule_picks_outside_entities(
        obs_overflow, (cur,), target_tie_rule_version=1, tank_focus=f_ov
    )


def test_version_2_grading_and_training_supervision_rewards_rejoin_and_keeps_v1_identical(
    tmp_path: Path,
) -> None:
    """Version 2 grades the tank rejoin move as required; Version 1 grades identically as before."""
    cur = make_actor(spawn_id=91, revision=12, distance=4.0, hp_pct=80, is_hitting_me=True)
    oth = make_actor(spawn_id=92, revision=12, distance=6.0, hp_pct=40, is_hitting_me=True)

    # Tick 0: helper 108 hits 92 while tank is on 91; tank does not switch yet (or switches on t=1).
    # Tick 1 (100 ms later): tank executes the v2 rejoin `Select(92)`.
    # Tick 2: tank is now on 92 and stays (`NoChange`).
    f0 = _frame(
        _tank_focus_obs(
            tick_ms=1_000, target=cur, nearby=(cur, oth), events=(_melee_hit(108, 92),)
        ),
        agent_id=1,
        session_id=7,
        episode_id=1,
        tick_id=0,
        target_action=None,
    )
    f1 = _frame(
        _tank_focus_obs(tick_ms=1_100, target=cur, nearby=(cur, oth)),
        agent_id=1,
        session_id=7,
        episode_id=1,
        tick_id=1,
        target_action=TargetAction(kind="Select", spawn_id=92, revision=12),
    )
    f2 = _frame(
        _tank_focus_obs(tick_ms=1_200, target=oth, nearby=(oth, cur)),
        agent_id=1,
        session_id=7,
        episode_id=1,
        tick_id=2,
        target_action=None,
    )
    cfg = BCTrainConfig(burn_in=0, train_len=3, device="cpu", use_bf16=False)

    # 1. Under Version 2: tick 1 Select(92) is NOT suppressed, taught positively, graded as clear!
    ep_v2 = prepare_episode((1, 7, 1), [f0, f1, f2], cfg, target_tie_rule_version=2)
    assert ep_v2.target_loss_suppressed is not None
    assert ep_v2.target_legacy_kept_switch is not None
    assert ep_v2.target_present_keeps is not None
    assert not bool(ep_v2.target_loss_suppressed[1])
    assert not bool(ep_v2.target_legacy_kept_switch[1])
    assert not bool(ep_v2.target_present_keeps[1])
    assert ep_v2.target_rule_ptr is not None
    assert int(ep_v2.target_rule_ptr[1]) == int(ep_v2.target_ptr[1])

    # Model making the rejoin move -> 0 missed switches, 0 needless switches, clear_choice_tp=1!
    preds_good = EpisodeActionPredictions.empty(3)
    preds_good.ptr_valid[:] = True
    preds_good.ptr_pred[1] = int(ep_v2.target_ptr[1])
    rep_good = compute_gameplay_target_metrics([ep_v2], [preds_good])
    assert rep_good.main_tank.clear_choice_tp == 1
    assert rep_good.main_tank.clear_choice_support == 1
    assert rep_good.main_tank.graded_switches == 1
    assert rep_good.main_tank.missed_switches == 0
    assert rep_good.main_tank.needless_switches == 0

    # Model staying on 91 -> misses the v2 rejoin switch!
    preds_stay = EpisodeActionPredictions.empty(3)
    preds_stay.ptr_valid[:] = True
    rep_stay = compute_gameplay_target_metrics([ep_v2], [preds_stay])
    assert rep_stay.main_tank.clear_choice_tp == 0
    assert rep_stay.main_tank.clear_choice_support == 1
    assert rep_stay.main_tank.missed_switches == 1

    # 2. Under Version 1 (and None): tick 1 Select(92) IS suppressed as legacy_kept_switch, and
    #    a model switching away is counted as a needless_switch (exact old v1 behavior)!
    ep_v1 = prepare_episode((1, 7, 1), [f0, f1, f2], cfg, target_tie_rule_version=1)
    ep_none = prepare_episode((1, 7, 1), [f0, f1, f2], cfg, target_tie_rule_version=None)
    assert ep_v1.target_legacy_kept_switch is not None
    assert bool(ep_v1.target_legacy_kept_switch[1])
    assert bool(ep_v1.target_loss_suppressed[1])  # type: ignore[index]
    rep_v1 = compute_gameplay_target_metrics([ep_v1], [preds_good])
    rep_none = compute_gameplay_target_metrics([ep_none], [preds_good])
    assert rep_v1.to_dict() == rep_none.to_dict()
    assert rep_v1.main_tank.needless_switches == 1
    assert rep_v1.main_tank.graded_switches == 0

    # 3. End-to-end via `.eqtraj` + `.report.json` (`load_episodes_from_paths`), including a gap
    #    that resets `TankFocus` history cleanly!
    hdr = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    v2_path = tmp_path / "tank_v2.eqtraj"
    write_eqtraj(v2_path, hdr, [f0, f1, f2])
    write_recording_report(
        v2_path,
        RecordingReport(
            frames=3,
            bytes=v2_path.stat().st_size,
            lost=0,
            error=None,
            observation_revision=OBSERVATION_REVISION,
            group_lines_spoken=False,
            target_tie_rule_version=2,
            assists_requested=0,
        ),
    )
    loaded_v2 = load_episodes_from_paths([v2_path], cfg)
    assert len(loaded_v2) == 1
    assert loaded_v2[0].target_tie_rule_version == 2
    assert loaded_v2[0].target_present_keeps is not None
    assert not bool(loaded_v2[0].target_present_keeps[1])

    # A gap between f0 and f1 clears remembered swings so f1 does NOT rejoin!
    gap_path = tmp_path / "tank_v2_gap.eqtraj"
    write_eqtraj(gap_path, hdr, [f0, f1, f2])
    write_recording_report(
        gap_path,
        RecordingReport(
            frames=3,
            bytes=gap_path.stat().st_size,
            lost=1,
            error=None,
            observation_revision=OBSERVATION_REVISION,
            group_lines_spoken=False,
            target_tie_rule_version=2,
            assists_requested=0,
            gaps=(RecordingGap(after_frames=1, lost=1),),
        ),
    )
    loaded_gap = load_episodes_from_paths([gap_path], cfg)
    assert len(loaded_gap) == 2
    assert loaded_gap[1].target_present_keeps is not None
    assert bool(loaded_gap[1].target_present_keeps[0])


@pytest.mark.parametrize("marked", [False, True])
def test_recording_rule_selects_shield_behavior(tmp_path: Path, marked: bool) -> None:
    """Read the same events under both rules, including a rule 3 file with no marks."""
    cur = make_actor(spawn_id=91, revision=12, distance=4.0, hp_pct=80, is_hitting_me=True)
    oth = make_actor(spawn_id=92, revision=12, distance=6.0, hp_pct=40, is_hitting_me=True)
    hit = dataclasses.replace(
        _melee_hit(92, 108, damage=3), is_melee=False, is_damage_shield=marked
    )
    obs = _tank_focus_obs(
        tick_ms=1_000, target=cur, nearby=(cur, oth), events=(_melee_hit(108, 92), hit)
    )
    hdr = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    cfg = BCTrainConfig(burn_in=0, train_len=1, device="cpu", use_bf16=False)
    paths = []
    for version in (2, 3):
        frame = _frame(
            obs,
            agent_id=1,
            session_id=version,
            episode_id=1,
            tick_id=0,
            target_action=TargetAction(kind="Select", spawn_id=92, revision=12),
        )
        path = tmp_path / f"tank_v{version}.eqtraj"
        write_eqtraj(path, hdr, [frame])
        write_recording_report(
            path,
            RecordingReport(
                frames=1,
                bytes=path.stat().st_size,
                lost=0,
                error=None,
                observation_revision=5,
                target_tie_rule_version=version,
            ),
        )
        paths.append(path)
    episodes = load_episodes_from_paths(paths, cfg)
    assert len(episodes) == 2
    assert {ep.target_tie_rule_version for ep in episodes} == {2, 3}
    for ep in episodes:
        stays = ep.target_tie_rule_version == 2 or not marked
        assert ep.target_present_keeps is not None
        assert bool(ep.target_present_keeps[0]) == stays
        assert ep.target_loss_suppressed is not None
        assert bool(ep.target_loss_suppressed[0]) == stays


def test_unknown_target_tie_rule_version_is_refused(tmp_path: Path) -> None:
    """Any unsupported `target_tie_rule_version` raises a clear ValueError at every entry point."""
    with pytest.raises(ValueError, match="Unsupported target_tie_rule_version=4"):
        validate_target_tie_rule_version(4)
    with pytest.raises(ValueError, match="Unsupported target_tie_rule_version=0"):
        validate_target_tie_rule_version(0)
    with pytest.raises(ValueError, match="Unsupported target_tie_rule_version=True"):
        validate_target_tie_rule_version(True)

    cur = make_actor(spawn_id=91, revision=12, distance=4.0, hp_pct=80, is_hitting_me=True)
    obs = _tank_focus_obs(tick_ms=1_000, target=cur, nearby=(cur,))
    with pytest.raises(ValueError, match="Unsupported target_tie_rule_version=4"):
        compute_target_tie_set(obs, (cur,), target_tie_rule_version=4)
    with pytest.raises(ValueError, match="Unsupported target_tie_rule_version=4"):
        build_target_training_supervision(
            obs, (cur,), TARGET_PTR_NO_CHANGE, target_tie_rule_version=4
        )

    f0 = _frame(obs, agent_id=1, session_id=9, episode_id=1, tick_id=0)
    cfg = BCTrainConfig(burn_in=0, train_len=1, device="cpu", use_bf16=False)
    with pytest.raises(ValueError, match="Unsupported target_tie_rule_version=4"):
        prepare_episode((1, 9, 1), [f0], cfg, target_tie_rule_version=4)

    # Also refused by `load_episodes_from_paths` (even with `allow_legacy_recordings=True`)!
    bad_path = tmp_path / "tank_v4.eqtraj"
    hdr = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    write_eqtraj(bad_path, hdr, [f0])
    write_recording_report(
        bad_path,
        RecordingReport(
            frames=1,
            bytes=bad_path.stat().st_size,
            lost=0,
            error=None,
            observation_revision=OBSERVATION_REVISION,
            group_lines_spoken=False,
            target_tie_rule_version=4,
            assists_requested=0,
        ),
    )
    with pytest.raises(
        ValueError,
        match=(
            r"Unsupported target_tie_rule_version=4 in tank_v4\.eqtraj; "
            r"supported versions are \[1, 2, 3\]"
        ),
    ):
        load_episodes_from_paths([bad_path], cfg)
    with pytest.raises(ValueError, match="Unsupported target_tie_rule_version=4"):
        load_episodes_from_paths(
            [bad_path],
            BCTrainConfig(burn_in=0, train_len=1, device="cpu", allow_legacy_recordings=True),
        )


def test_build_tank_focus_snapshots_resets_on_session_revision_and_role_change() -> None:
    """Session/admission/epoch/reset changes and helper or NPC revision changes clear focus."""
    cur = make_actor(spawn_id=91, revision=12, distance=4.0, hp_pct=80, is_hitting_me=True)
    oth = make_actor(spawn_id=92, revision=12, distance=6.0, hp_pct=40, is_hitting_me=True)
    obs0 = _tank_focus_obs(
        tick_ms=1_000, target=cur, nearby=(cur, oth), events=(_melee_hit(108, 92),)
    )
    obs1_ok = _tank_focus_obs(tick_ms=1_100, target=cur, nearby=(cur, oth))
    f0 = _frame(obs0, agent_id=1, session_id=1, episode_id=1, tick_id=0)
    f1_new_session = _frame(obs1_ok, agent_id=1, session_id=2, episode_id=1, tick_id=1)
    snaps_sess = build_tank_focus_snapshots([f0, f1_new_session])
    assert snaps_sess[0].helped((92, 12))
    assert not snaps_sess[1].helped((92, 12))

    # Helper revision changes from 3 -> 4 -> drops old swing!
    new_group = (_helper_member(0, 107, 3), _helper_member(1, 108, 4))
    obs_rev = _tank_focus_obs(tick_ms=1_100, target=cur, nearby=(cur, oth), group=new_group)
    f1_rev = _frame(obs_rev, agent_id=1, session_id=1, episode_id=1, tick_id=1)
    snaps_rev = build_tank_focus_snapshots([f0, f1_rev])
    assert not snaps_rev[1].helped((92, 12))

    # NPC revision changes from 12 -> 13 -> drops old swing!
    oth_rev = dataclasses.replace(oth, revision=13)
    obs_npc_rev = _tank_focus_obs(tick_ms=1_100, target=cur, nearby=(cur, oth_rev))
    f1_npc = _frame(obs_npc_rev, agent_id=1, session_id=1, episode_id=1, tick_id=1)
    snaps_npc = build_tank_focus_snapshots([f0, f1_npc])
    assert not snaps_npc[1].helped((92, 12))
    assert not snaps_npc[1].helped((92, 13))

    # Switching away from MainTank clears focus history immediately.
    obs_solo = _tank_focus_obs(tick_ms=1_100, target=cur, nearby=(cur, oth), role="Solo")
    f1_solo = _frame(obs_solo, agent_id=1, session_id=1, episode_id=1, tick_id=1)
    snaps_solo = build_tank_focus_snapshots([f0, f1_solo])
    assert not snaps_solo[1].helped((92, 12))


@pytest.mark.parametrize("version", [2, 3])
def test_tank_omits_five_seconds_after_gap_from_target_grading_and_loss(
    tmp_path: Path,
    version: int,
) -> None:
    """After a gap without an explicit reset, both rules omit 5 s of tank grading."""
    cur = make_actor(spawn_id=91, revision=12, distance=4.0, hp_pct=80, is_hitting_me=True)
    oth = make_actor(spawn_id=92, revision=12, distance=6.0, hp_pct=40, is_hitting_me=True)

    # f0 before gap: helper swings at 92. Gap drops frames.
    # f1 (1100 ms, +0 ms) & f2 (6099 ms, +4999 ms): inside 5 s post-gap warmup -> omitted!
    # f3 (6100 ms, +5000 ms): warmup expired -> normal grading resumes!
    f0 = _frame(
        _tank_focus_obs(
            tick_ms=1_000, target=cur, nearby=(cur, oth), events=(_melee_hit(108, 92),)
        ),
        agent_id=1,
        session_id=7,
        episode_id=1,
        tick_id=0,
    )
    f1 = _frame(
        _tank_focus_obs(tick_ms=1_100, target=cur, nearby=(cur, oth)),
        agent_id=1,
        session_id=7,
        episode_id=1,
        tick_id=1,
        target_action=TargetAction(kind="Select", spawn_id=92, revision=12),
    )
    f2 = _frame(
        _tank_focus_obs(tick_ms=6_099, target=cur, nearby=(cur, oth)),
        agent_id=1,
        session_id=7,
        episode_id=1,
        tick_id=2,
        target_action=TargetAction(kind="Select", spawn_id=92, revision=12),
    )
    f3 = _frame(
        _tank_focus_obs(tick_ms=6_100, target=cur, nearby=(cur, oth)),
        agent_id=1,
        session_id=7,
        episode_id=1,
        tick_id=3,
        target_action=TargetAction(kind="Select", spawn_id=92, revision=12),
    )
    hdr = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    gap_path = tmp_path / f"tank_v{version}_gap_5s.eqtraj"
    write_eqtraj(gap_path, hdr, [f0, f1, f2, f3])
    write_recording_report(
        gap_path,
        RecordingReport(
            frames=4,
            bytes=gap_path.stat().st_size,
            lost=1,
            error=None,
            observation_revision=OBSERVATION_REVISION,
            group_lines_spoken=False,
            target_tie_rule_version=version,
            assists_requested=0,
            gaps=(RecordingGap(after_frames=1, lost=1),),
        ),
    )
    cfg = BCTrainConfig(burn_in=0, train_len=4, device="cpu", use_bf16=False)
    loaded = load_episodes_from_paths([gap_path], cfg)
    assert len(loaded) == 2
    post = loaded[1]
    assert post.target_post_gap_focus_uncertain is not None
    assert post.target_loss_suppressed is not None
    assert post.target_legacy_kept_switch is not None
    assert list(post.target_post_gap_focus_uncertain) == [True, True, False]
    assert list(post.target_loss_suppressed) == [True, True, True]
    assert list(post.target_legacy_kept_switch) == [False, False, True]

    # Model switching to 92 on all 3 post-gap ticks: ticks 0..1 are omitted (0 needless switches),
    # only tick 2 (+5000 ms) is graded and counted as 1 needless switch!
    preds = EpisodeActionPredictions.empty(post.length)
    preds.ptr_valid[:] = True
    preds.ptr_pred[:] = post.target_ptr
    rep = compute_gameplay_target_metrics([post], [preds])
    assert rep.main_tank.wrong_rank_graded == 1
    assert rep.main_tank.needless_switches == 1
    assert rep.main_tank.suppressed_legacy_kept_switches == 1

    # Explicit episode_reset right after the gap clears live focus too, so warmup is not needed.
    f1_reset = dataclasses.replace(f1, episode_reset=True)
    snaps_reset = build_tank_focus_snapshots([f0, f1_reset], gap_offsets=(1,))
    assert not snaps_reset[1].is_post_gap_uncertain(f1_reset.obs)


def test_current_role_and_tank_choice_match_rust_member_checks() -> None:
    """`current_role` and `tank_choice_from_obs` refuse dead, NPC, self, or duplicate members."""
    raw = make_group_obs(tick_ms=2_000)
    mob = make_actor(spawn_id=501, revision=1, distance=8.0, hitting_group_member=101)
    obs_distant = dataclasses.replace(raw, nearby=(mob,), events=())
    assert current_role(obs_distant) == "MeleeDps"
    assert tank_choice_from_obs(obs_distant, (mob,)) == 501

    # Living player actor for the assisted tank -> valid.
    tank_alive = make_actor(
        spawn_id=101,
        revision=2,
        kind="Player",
        attackable=False,
        goal_authorized=False,
        posture="Standing",
        is_group_member=True,
    )
    obs_alive = dataclasses.replace(obs_distant, nearby=(mob, tank_alive))
    assert current_role(obs_alive) == "MeleeDps"
    assert tank_choice_from_obs(obs_alive, (mob, tank_alive)) == 501

    # Dead assisted member -> refused (matches `arbitrate.rs::member`).
    tank_dead = dataclasses.replace(tank_alive, posture="Dead")
    obs_dead = dataclasses.replace(obs_distant, nearby=(mob, tank_dead))
    assert current_role(obs_dead) is None
    assert tank_choice_from_obs(obs_dead, (mob, tank_dead)) is None

    # FollowMember with dead leader -> refused.
    obs_follow_dead = dataclasses.replace(
        obs_dead,
        goal=GoalDirective(
            kind="FollowMember", member_spawn_id=101, member_revision=2, distance=10.0
        ),
    )
    assert current_role(obs_follow_dead) is None

    # Non-player actor sharing the member spawn_id -> refused.
    tank_npc = dataclasses.replace(tank_alive, kind="Npc")
    assert current_role(dataclasses.replace(obs_distant, nearby=(mob, tank_npc))) is None

    # Self spawn_id or duplicate roster entry -> refused.
    obs_self = dataclasses.replace(
        obs_distant, self_state=dataclasses.replace(obs_distant.self_state, spawn_id=101)
    )
    assert current_role(obs_self) is None
    dup_group = (obs_distant.group[0], obs_distant.group[0])
    assert current_role(dataclasses.replace(obs_distant, group=dup_group)) is None
