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
    RecordingReport,
    read_recording_report,
    recording_report_path,
    write_eqtraj,
    write_recording_report,
)
from eq_agent_trainer.featurizer import (
    TARGET_PTR_ASSIST_OFFSET,
    TARGET_PTR_DIM,
    TARGET_PTR_ENTITY_OFFSET,
    TARGET_PTR_NO_CHANGE,
)
from eq_agent_trainer.model import TacticalPolicyNet
from eq_agent_trainer.targeting import (
    DEFAULT_TARGET_QUALITY_BARS,
    TargetQualityBars,
    build_tank_target_timeline,
    build_target_training_supervision,
    compute_gameplay_target_metrics,
    compute_target_tie_set,
    evaluate_target_quality_bars,
    hp_within_tie,
    lookup_tank_target_spawn_id,
    opponent_priority_rank,
    tank_choice_from_obs,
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


def test_supervision_equal_flip_and_stay_diagnostics() -> None:
    """Verify multi-positive mask, equal-flip suppression, and non-suppressing stay checks."""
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

    # 1. Switching FROM outside tie set (mob_far) TO mob_b -> multi-positive {0, 1}, NOT suppressed.
    obs_from_far = _clean_solo_obs(role="MainTank", nearby=mobs, target=mob_far)
    sup_switch = build_target_training_supervision(obs_from_far, mobs, TARGET_PTR_ENTITY_OFFSET + 1)
    assert bool(sup_switch.positive_mask[TARGET_PTR_ENTITY_OFFSET + 0])
    assert bool(sup_switch.positive_mask[TARGET_PTR_ENTITY_OFFSET + 1])
    assert not bool(sup_switch.positive_mask[TARGET_PTR_ENTITY_OFFSET + 2])
    assert not sup_switch.suppress_target_loss
    assert not sup_switch.flipped_between_equals
    assert not sup_switch.stay_best_rank_outside_tie
    assert not sup_switch.stay_worse_rank

    # 2. Flipping between equals (mob_a -> mob_b, both in tie_slots) -> suppressed equal flip!
    obs_on_a = _clean_solo_obs(role="MainTank", nearby=mobs, target=mob_a)
    sup_flip = build_target_training_supervision(obs_on_a, mobs, TARGET_PTR_ENTITY_OFFSET + 1)
    assert sup_flip.flipped_between_equals
    assert not sup_flip.stay_best_rank_outside_tie
    assert not sup_flip.stay_worse_rank
    assert sup_flip.suppress_target_loss

    # 3. Staying (NoChange) on mob_far (40% HP, best_rank=1, outside tie set) -> simply right!
    # Not suppressed from loss, recorded in diagnostic counter `stay_best_rank_outside_tie`.
    sup_stay_far = build_target_training_supervision(obs_from_far, mobs, TARGET_PTR_NO_CHANGE)
    assert sup_stay_far.stay_best_rank_outside_tie
    assert not sup_stay_far.stay_worse_rank
    assert not sup_stay_far.flipped_between_equals
    assert not sup_stay_far.suppress_target_loss
    assert bool(sup_stay_far.positive_mask[TARGET_PTR_NO_CHANGE])

    # 4. Staying (NoChange) on mob_a (inside tie_slots) -> normal stay, NOT flagged.
    sup_stay_ok = build_target_training_supervision(obs_on_a, mobs, TARGET_PTR_NO_CHANGE)
    assert not sup_stay_ok.stay_best_rank_outside_tie
    assert not sup_stay_ok.stay_worse_rank
    assert not sup_stay_ok.suppress_target_loss

    # 5. Staying (NoChange) on worse-rank mob (rank 3 vs best_rank 1) -> `stay_worse_rank` check.
    mob_calm = make_actor(spawn_id=204, revision=1, distance=18.0, hp_pct=80, is_hitting_me=False)
    obs_worse = _clean_solo_obs(role="MainTank", nearby=(mob_a, mob_calm), target=mob_calm)
    sup_worse = build_target_training_supervision(
        obs_worse, (mob_a, mob_calm), TARGET_PTR_NO_CHANGE
    )
    assert not sup_worse.stay_best_rank_outside_tie
    assert sup_worse.stay_worse_rank
    assert not sup_worse.suppress_target_loss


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
    """Verify all 5 bars, leaving a best-rank stay is a needless switch, and direct tank credit."""
    raw_grp = make_group_obs(tick_ms=2000)
    # Build two mobs for a MeleeDps helper assisting MainTank (spawn_id=101, revision=2).
    mob_near = make_actor(spawn_id=501, revision=7, distance=8.0, hp_pct=90, is_hitting_me=False)
    mob_tank = make_actor(spawn_id=502, revision=9, distance=16.0, hp_pct=40, is_hitting_me=False)
    obs_stay = dataclasses.replace(raw_grp, target=mob_tank, nearby=(mob_near, mob_tank))
    obs_assist = dataclasses.replace(raw_grp, target=None, nearby=(mob_near, mob_tank))

    # Tick 0: helper stays (NoChange) on mob_tank (same as tank's target -> inside tie set).
    # Tick 1: helper assists tank (gt = Assist(tank)); model selects mob_tank directly!
    f0 = _frame(obs_stay, tick_id=0, target_action=None)
    f1 = _frame(
        dataclasses.replace(obs_assist, tick_ms=2100),
        tick_id=1,
        target_action=TargetAction(kind="Assist", member_spawn_id=101, member_revision=2),
    )
    cfg = BCTrainConfig(burn_in=0, train_len=2, device="cpu", use_bf16=False)
    # Supply tank's target spawn_id=502 (matching by spawn_id despite different revision).
    # mob_tank has lower HP (40 < 90) and both are in melee range, so mob_tank is in the tie set.
    ep = prepare_episode((1, 10, 1), [f0, f1], cfg, tank_target_spawn_ids=[502, 502])
    assert ep.target_stay_best_outside_tie is not None
    assert not bool(ep.target_stay_best_outside_tie.any())
    assert ep.target_loss_suppressed is not None and not bool(ep.target_loss_suppressed.any())
    assert ep.target_tank_entity_slot is not None and int(ep.target_tank_entity_slot[1]) == 1

    # Good model stays on mob_tank on tick 0 and selects mob_tank directly on tick 1.
    preds = EpisodeActionPredictions.empty(2)
    preds.ptr_valid[:] = True
    preds.ptr_pred[0] = TARGET_PTR_NO_CHANGE
    preds.ptr_pred[1] = TARGET_PTR_ENTITY_OFFSET + 1

    assert ep.target_tank_assist_slot is not None
    base_preds = EpisodeActionPredictions.empty(2)
    base_preds.ptr_valid[:] = True
    base_preds.ptr_pred[0] = TARGET_PTR_NO_CHANGE
    base_preds.ptr_pred[1] = TARGET_PTR_ASSIST_OFFSET + int(ep.target_tank_assist_slot[1])

    rep = compute_gameplay_target_metrics([ep], [preds], baseline_preds=[base_preds])
    assert rep.all.stay_best_rank_outside_tie_steps == 0
    assert rep.all.stay_worse_rank_steps == 0
    assert rep.all.needless_switches == 0
    assert rep.all.wrong_rank_count == 0
    assert rep.helpers.helpers_on_tank_target_hits == 2
    assert rep.helpers.helpers_on_tank_target_total == 2
    assert rep.helpers.helpers_on_tank_target_rate == pytest.approx(1.0)
    assert rep.helpers.assist_or_tank_direct_tp == 1
    assert rep.helpers.assist_or_tank_direct_support == 1
    assert rep.bars_passed is not None
    assert rep.bars_passed["wrong_rank"] is True
    assert rep.bars_passed["helpers_on_tank_target"] is True
    assert rep.bars_passed["needless_switches"] is True
    assert rep.bars_passed["passed_all"] is True

    # Leaving a best-rank stay counts as a needless switch and exceeds 2.0/fighting-hour bar.
    bad_preds = EpisodeActionPredictions.empty(2)
    bad_preds.ptr_valid[:] = True
    bad_preds.ptr_pred[0] = TARGET_PTR_ENTITY_OFFSET + 0  # leaves mob_tank -> needless switch!
    bad_preds.ptr_pred[1] = TARGET_PTR_ENTITY_OFFSET + 0  # wrong mob (not tank's mob)
    bad_rep = compute_gameplay_target_metrics([ep], [bad_preds], baseline_preds=[base_preds])
    assert bad_rep.all.needless_switches == 1
    assert bad_rep.all.fighting_ticks == 2
    assert bad_rep.all.needless_switches_per_fighting_hour is not None
    assert bad_rep.all.needless_switches_per_fighting_hour > 2.0
    assert bad_rep.helpers.helpers_on_tank_target_rate == pytest.approx(0.0)
    assert bad_rep.bars_passed is not None
    assert bad_rep.bars_passed["needless_switches"] is False
    assert bad_rep.bars_passed["helpers_on_tank_target"] is False
    assert bad_rep.bars_passed["passed_all"] is False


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
    )["wrong_rank"] in (True, False)
