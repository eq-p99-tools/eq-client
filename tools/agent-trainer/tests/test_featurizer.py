"""Unit tests for egocentric featurization, invariance, deterministic ordering, and action masks."""

from __future__ import annotations

import dataclasses
import math
import random
from pathlib import Path

import numpy as np
import pytest
import torch

from eq_agent_trainer.constants import ABILITY_SLOTS, MAX_GROUP_MEMBERS, MAX_NEARBY_ACTORS
from eq_agent_trainer.contract import (
    ActionOutcome,
    ActionOutcomeStage,
    ActorObs,
    AgentEvent,
    AgentIntent,
    AgentObservation,
    CombatIntent,
    ConColorValue,
    GoalDirective,
    GroupMemberObs,
    LocomotionIntent,
    NavHintObs,
    PendingInviteObs,
    SelfObs,
    TargetAction,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.featurizer import (
    ENTITY_DIM,
    EQ_FULL_TURN,
    GROUP_DIM,
    SELF_DIM,
    TARGET_PTR_ASSIST_OFFSET,
    TARGET_PTR_CLEAR,
    TARGET_PTR_ENTITY_OFFSET,
    TARGET_PTR_NO_CHANGE,
    EventRingAccumulator,
    FeaturizerConfig,
    compute_action_masks,
    decode_actions_to_intent,
    encode_frame_to_labels,
    featurize_observation,
    target_ptr_changes_target,
)
from eq_agent_trainer.ipc_server import load_engine_from_checkpoint
from eq_agent_trainer.model import TacticalPolicyNet
from tests.synthetic_fixtures import (
    make_abilities,
    make_actor,
    make_group_obs,
    make_solo_obs,
    make_trajectory_frames,
)


def _rotate_xy_eq(x: float, y: float, delta_heading: float) -> tuple[float, float]:
    """Rotate EQ world XY coordinates by `delta_heading` (in [0, 512) heading units).

    Matches `heading_direction(h) = (sin θ, cos θ)`:
    `fwd(θ + φ) = (x cos φ + y sin φ, -x sin φ + y cos φ)`.
    """
    phi = (delta_heading / EQ_FULL_TURN) * math.tau
    c = math.cos(phi)
    s = math.sin(phi)
    return (x * c + y * s, -x * s + y * c)


def _transform_obs_rigid(
    obs: AgentObservation,
    *,
    translation: tuple[float, float, float],
    delta_heading: float,
) -> AgentObservation:
    """Apply a rigid 3D translation + EQ yaw rotation to every world-frame field of `obs`."""
    tx, ty, tz = translation

    def xform_pos(p: tuple[float, float, float]) -> tuple[float, float, float]:
        rx, ry = _rotate_xy_eq(p[0], p[1], delta_heading)
        return (rx + tx, ry + ty, p[2] + tz)

    def xform_vel(v: tuple[float, float, float]) -> tuple[float, float, float]:
        rx, ry = _rotate_xy_eq(v[0], v[1], delta_heading)
        return (rx, ry, v[2])

    def xform_heading(h: float) -> float:
        return (h + delta_heading) % EQ_FULL_TURN

    def xform_actor(a: ActorObs) -> ActorObs:
        return dataclasses.replace(
            a,
            pos=xform_pos(a.pos),
            vel=xform_vel(a.vel),
            heading=xform_heading(a.heading),
        )

    def xform_group(m: GroupMemberObs) -> GroupMemberObs:
        return dataclasses.replace(m, pos=None if m.pos is None else xform_pos(m.pos))

    goal = obs.goal
    if goal.kind in ("HoldCamp", "MoveTo"):
        gx, gy, gz = xform_pos((goal.x, goal.y, goal.z))
        goal = dataclasses.replace(goal, x=gx, y=gy, z=gz)

    self_s = dataclasses.replace(
        obs.self_state,
        pos=xform_pos(obs.self_state.pos),
        vel=xform_vel(obs.self_state.vel),
        heading=xform_heading(obs.self_state.heading),
    )
    return dataclasses.replace(
        obs,
        goal=goal,
        self_state=self_s,
        target=None if obs.target is None else xform_actor(obs.target),
        nearby=tuple(xform_actor(a) for a in obs.nearby),
        group=tuple(xform_group(m) for m in obs.group),
    )


def test_zero_nans_and_exact_shapes_on_normal_empty_and_corrupted_inputs() -> None:
    """Verify zero NaNs/Infs and exact shapes across normal, empty, and non-finite inputs."""
    solo_f = featurize_observation(make_solo_obs())
    assert solo_f.self_vec.shape == (SELF_DIM,)
    assert solo_f.entities.shape == (MAX_NEARBY_ACTORS, ENTITY_DIM)
    assert solo_f.entity_mask.shape == (MAX_NEARBY_ACTORS,)
    assert solo_f.group.shape == (MAX_GROUP_MEMBERS, GROUP_DIM)
    assert solo_f.group_mask.shape == (MAX_GROUP_MEMBERS,)
    assert np.isfinite(solo_f.self_vec).all()
    assert np.isfinite(solo_f.entities).all()
    assert np.isfinite(solo_f.group).all()

    # Empty observation with all Optionals None and NaN/Inf floats injected
    corrupt_actor = make_actor(
        pos=(float("nan"), float("inf"), float("-inf")),
        vel=(float("nan"), 1e9, -1e9),
        distance=float("nan"),
        rel_bearing=float("nan"),
        target_facing_rel=float("inf"),
        body_radius=float("nan"),
        melee_reach=float("inf"),
        hp_pct=None,
        level=None,
        con_known=False,
        con_color=None,
    )
    empty_obs = AgentObservation(
        schema_version=1,
        tick_ms=0,
        admission_id=1,
        zone="",
        goal=GoalDirective(kind="Idle"),
        goal_has_live_target=False,
        self_state=SelfObs(
            spawn_id=1,
            level=1,
            class_id=0,
            pos=(0.0, 0.0, 0.0),
            vel=(float("nan"), float("inf"), float("-inf")),
            heading=0.0,
            posture="Standing",
            stunned=False,
            unconscious=False,
            stuck=False,
            hp_pct=100,
            hp_cur=None,
            hp_max=None,
            endurance_pct=None,
            auto_attack_on=False,
            abilities=(),
            buff_ids=(),
        ),
        target=None,
        nearby=(corrupt_actor,),
        group=(),
        pending_invite=None,
        nav_hint=NavHintObs(
            navmesh_ready=False,
            target_reachable=None,
            target_los=None,
            clearance_rays=(float("nan"), float("inf"), -5.0, 0.0, 10.0, 20.0, 30.0, 50.0),
        ),
        events=(),
        action_outcomes=(),
    )
    empty_f = featurize_observation(empty_obs)
    assert np.isfinite(empty_f.self_vec).all()
    assert np.isfinite(empty_f.entities).all()
    assert np.isfinite(empty_f.group).all()


@pytest.mark.parametrize("delta_heading", [37.5, 128.0, 256.0, 384.0, 477.25])
@pytest.mark.parametrize("translation", [(0.0, 0.0, 0.0), (500.0, -1250.0, 75.0)])
def test_exact_translation_and_yaw_rotation_invariance(
    delta_heading: float, translation: tuple[float, float, float]
) -> None:
    """Features must be strictly invariant to arbitrary 3D translation and yaw rotation."""
    for base_obs in (
        make_solo_obs(),
        make_group_obs(),
        dataclasses.replace(
            make_solo_obs(),
            goal=GoalDirective(kind="MoveTo", x=-40.0, y=85.0, z=12.0, stop_radius=5.0),
        ),
    ):
        transformed = _transform_obs_rigid(
            base_obs, translation=translation, delta_heading=delta_heading
        )
        f0 = featurize_observation(base_obs)
        f1 = featurize_observation(transformed)

        np.testing.assert_allclose(f1.self_vec, f0.self_vec, rtol=1e-5, atol=1e-5)
        np.testing.assert_allclose(f1.entities, f0.entities, rtol=1e-5, atol=1e-5)
        np.testing.assert_allclose(f1.group, f0.group, rtol=1e-5, atol=1e-5)
        np.testing.assert_array_equal(f1.entity_mask, f0.entity_mask)
        np.testing.assert_array_equal(f1.group_mask, f0.group_mask)


def test_no_absolute_heading_or_strings_enter_features() -> None:
    """Changing absolute heading (when stationary, no spatial goal) or strings changes nothing."""
    base = dataclasses.replace(
        make_solo_obs(heading=10.0),
        goal=GoalDirective(kind="Idle"),
        self_state=dataclasses.replace(
            make_solo_obs().self_state, vel=(0.0, 0.0, 0.0), heading=10.0
        ),
        group=(),
    )
    rotated_heading_only = dataclasses.replace(
        base,
        zone="different_zone_name",
        self_state=dataclasses.replace(base.self_state, heading=311.5),
        target=dataclasses.replace(base.target, name="SomeMobName") if base.target else None,
        nearby=tuple(dataclasses.replace(a, name=f"Actor_{i}") for i, a in enumerate(base.nearby)),
        pending_invite=PendingInviteObs(invitation_id=1, inviter="SomePlayer"),
        events=(
            *base.events,
            AgentEvent(kind="Chat", channel="Say", sender="Alice", text="hello"),
        ),
    )
    f0 = featurize_observation(base)
    f1 = featurize_observation(rotated_heading_only)
    np.testing.assert_array_equal(f0.self_vec, f1.self_vec)
    np.testing.assert_array_equal(f0.entities, f1.entities)
    np.testing.assert_array_equal(f0.group, f1.group)


def test_deterministic_group_order_by_leader_spawn_id_and_roster_index() -> None:
    """Group order is invariant to input permutation: leader, in-zone spawn_id, out-of-zone."""
    base = make_group_obs()
    expected_ids = [(101, 2), (102, 4), (105, 1), (None, 0), (None, 3)]

    f_ref = featurize_observation(base)
    assert [(m.spawn_id, m.roster_index) for m in f_ref.ordered_group] == expected_ids

    rng = random.Random(123)
    members = list(base.group)
    for _ in range(20):
        rng.shuffle(members)
        shuffled_obs = dataclasses.replace(base, group=tuple(members))
        f_shuf = featurize_observation(shuffled_obs)
        assert [(m.spawn_id, m.roster_index) for m in f_shuf.ordered_group] == expected_ids
        np.testing.assert_array_equal(f_shuf.group, f_ref.group)
        np.testing.assert_array_equal(f_shuf.group_mask, f_ref.group_mask)


def test_target_always_included_when_more_than_24_nearby_actors() -> None:
    """Even when 30 nearby actors exist and target is farthest, target stays in the 24 slots."""
    nearby = tuple(
        make_actor(spawn_id=500 + i, distance=float(i + 1), pos=(float(i + 1), 0.0, 0.0))
        for i in range(30)
    )
    far_target = make_actor(spawn_id=999, revision=7, distance=95.0, pos=(95.0, 0.0, 0.0))
    obs = dataclasses.replace(make_solo_obs(), target=far_target, nearby=nearby)

    feat = featurize_observation(obs)
    assert len(feat.ordered_entities) == MAX_NEARBY_ACTORS
    keys = [(a.spawn_id, a.revision) for a in feat.ordered_entities]
    assert (999, 7) in keys
    t_slot = keys.index((999, 7))
    # is_current_target is at offset 4 (kind) + 4 (hostility) + 2 (attackable, goal_authorized) = 10
    assert feat.entities[t_slot, 10] == 1.0
    assert float(feat.entities[:, 10].sum()) == 1.0


def test_con_known_gates_con_color_and_ability_slots_are_canonical() -> None:
    """`con_color` one-hot is zeroed when `con_known=False`; abilities map to canonical slots."""
    stale_con_actor = make_actor(
        spawn_id=250, con_known=False, con_color=ConColorValue("Red"), distance=5.0
    )
    other_con_actor = make_actor(
        spawn_id=251, con_known=True, con_color=ConColorValue("Other", 77), distance=8.0
    )
    reversed_abilities = tuple(reversed(make_abilities(ready=("Taunt",))))
    obs = dataclasses.replace(
        make_solo_obs(),
        self_state=dataclasses.replace(make_solo_obs().self_state, abilities=reversed_abilities),
        target=stale_con_actor,
        nearby=(stale_con_actor, other_con_actor),
    )
    feat = featurize_observation(obs)

    # con_known is at offset 13 + 7 + 5 + 2 + 2 = 29; con_color one-hot is [30..38)
    assert feat.entities[0, 29] == 0.0
    assert float(feat.entities[0, 30:38].sum()) == 0.0
    assert feat.entities[1, 29] == 1.0
    assert feat.entities[1, 37] == 1.0  # slot 7 == "Other"

    # Taunt is slot 9 in ABILITY_SLOTS; abilities start at offset 7+3+5+16+18 = 49
    taunt_slot = ABILITY_SLOTS.index("Taunt")
    ab_off = 49 + taunt_slot * 3
    assert feat.self_vec[ab_off] == 1.0  # has_skill
    assert feat.self_vec[ab_off + 1] == 1.0  # ready
    assert feat.self_vec[ab_off + 2] == 0.0  # remaining_ms


def test_event_ring_accumulator_decay_and_reset() -> None:
    """Short (1 s) counters decay faster than long (5 s) counters and zero on reset."""
    ring = EventRingAccumulator()
    obs0 = dataclasses.replace(
        make_solo_obs(tick_ms=1000),
        events=(
            AgentEvent(
                kind="CombatHit", attacker_id=100, defender_id=201, damage=100, is_melee=True
            ),
            AgentEvent(kind="ActorDied", spawn_id=201, was_target=True),
        ),
        action_outcomes=(
            ActionOutcome(
                origin_tick_id=1,
                head="AutoAttack",
                stage=ActionOutcomeStage(kind="Rejected", reason="TargetPendingConfirmation"),
            ),
        ),
    )
    v0 = ring.update(obs0, reset=True)
    # 1.0 s and 5.0 s start equal on the same tick
    assert v0[0] == pytest.approx(v0[8])
    assert v0[6] > 0.0  # target_pending_rejects
    assert v0[7] > 0.0  # killed_target_recent

    # 1 second later with no new events: short decays by exp(-1), long by exp(-0.2)
    obs1 = dataclasses.replace(obs0, tick_ms=2000, events=(), action_outcomes=())
    v1 = ring.update(obs1)
    assert 0.0 < v1[0] < v1[8]
    assert 0.0 < v1[7] < v1[15]

    # Reset zeroes history
    v2 = ring.update(obs1, reset=True)
    assert float(v2.sum()) == 0.0


def test_hard_action_masks_and_attack_off_always_unmasked_across_target_changes() -> None:
    """Verify every head mask rule, especially `AttackOff` staying unmasked on target change."""
    obs_atk_on = make_solo_obs(auto_attack_on=True)
    feat_no_change = featurize_observation(obs_atk_on, target_changed=False)
    feat_changed = featurize_observation(obs_atk_on, target_changed=True)

    # Every head always has index 0 unmasked (never all-False)
    for m in (
        feat_changed.masks.locomotion_mode,
        feat_changed.masks.target_ptr,
        feat_changed.masks.auto_attack,
        feat_changed.masks.ability,
        feat_changed.masks.posture,
    ):
        assert bool(m[0]) is True

    # Target-mutation barrier: AttackOn masked, ALL abilities masked, AttackOff STILL UNMASKED!
    assert bool(feat_changed.masks.auto_attack[1]) is False  # AttackOn blocked
    assert bool(feat_changed.masks.auto_attack[2]) is True  # AttackOff ALWAYS unmasked when on!
    assert not bool(feat_changed.masks.ability[1:].any())  # all abilities blocked on target change

    # Without target change, ready offensive abilities (Kick, Bash, Taunt) are unmasked
    assert bool(feat_no_change.masks.ability[1 + ABILITY_SLOTS.index("Kick")]) is True
    assert bool(feat_no_change.masks.ability[1 + ABILITY_SLOTS.index("Bash")]) is True
    assert bool(feat_no_change.masks.ability[1 + ABILITY_SLOTS.index("FlyingKick")]) is False

    # When auto_attack_on=False, AttackOff is masked; AttackOn allowed without target change
    obs_atk_off = make_solo_obs(auto_attack_on=False)
    m_off_same = featurize_observation(obs_atk_off, target_changed=False).masks
    m_off_changed = featurize_observation(obs_atk_off, target_changed=True).masks
    assert bool(m_off_same.auto_attack[1]) is True
    assert bool(m_off_same.auto_attack[2]) is False
    assert bool(m_off_changed.auto_attack[1]) is False
    assert bool(m_off_changed.auto_attack[2]) is False

    # Combat goal masks !goal_authorized entity (neutral_npc is slot 1)
    assert bool(m_off_same.target_ptr[TARGET_PTR_ENTITY_OFFSET + 0]) is True
    assert bool(m_off_same.target_ptr[TARGET_PTR_ENTITY_OFFSET + 1]) is False

    # Sit is masked when is_hitting_me is True or auto_attack_on is True
    assert bool(m_off_same.posture[2]) is False  # mob_target has is_hitting_me=True
    calm_mob = dataclasses.replace(obs_atk_off.nearby[0], is_hitting_me=False)
    calm_obs = dataclasses.replace(
        obs_atk_off, target=calm_mob, nearby=(calm_mob, obs_atk_off.nearby[1])
    )
    calm_masks = featurize_observation(calm_obs).masks
    assert bool(calm_masks.posture[1]) is False  # already Standing
    assert bool(calm_masks.posture[2]) is True  # safe to Sit

    # Sitting masks Steer/StickTarget/Navigate/AttackOn/abilities/Sit; allows Stand
    sitting_obs = dataclasses.replace(
        calm_obs, self_state=dataclasses.replace(calm_obs.self_state, posture="Sitting")
    )
    sit_masks = featurize_observation(sitting_obs).masks
    assert sit_masks.steer_active is False
    assert bool(sit_masks.locomotion_mode[2]) is False
    assert bool(sit_masks.locomotion_mode[3]) is False
    assert bool(sit_masks.auto_attack[1]) is False
    assert not bool(sit_masks.ability[1:].any())
    assert bool(sit_masks.posture[1]) is True
    assert bool(sit_masks.posture[2]) is False

    # Out-of-melee-range masks offensive melee abilities but keeps self-utility Mend unmasked
    far_mob = dataclasses.replace(calm_mob, in_melee_range=False)
    mend_obs = dataclasses.replace(
        calm_obs,
        target=far_mob,
        nearby=(far_mob,),
        self_state=dataclasses.replace(
            calm_obs.self_state, abilities=make_abilities(ready=("Kick", "Mend"))
        ),
    )
    mend_masks = featurize_observation(mend_obs).masks
    assert bool(mend_masks.ability[1 + ABILITY_SLOTS.index("Kick")]) is False
    assert bool(mend_masks.ability[1 + ABILITY_SLOTS.index("Mend")]) is True


def test_group_assist_masks_and_target_mutation_detection() -> None:
    """In-zone members with revision are unmasked for Assist; out-of-zone are masked."""
    obs = make_group_obs()
    feat = featurize_observation(obs)
    # Ordered group: 3 in-zone (indices 0,1,2) + 2 out-of-zone (indices 3,4) + 1 padding (5)
    assert list(feat.masks.target_ptr[TARGET_PTR_ASSIST_OFFSET : TARGET_PTR_ASSIST_OFFSET + 6]) == [
        True,
        True,
        True,
        False,
        False,
        False,
    ]
    assert target_ptr_changes_target(obs, TARGET_PTR_NO_CHANGE, feat.ordered_entities) is False
    assert target_ptr_changes_target(obs, TARGET_PTR_CLEAR, feat.ordered_entities) is True
    assert (
        target_ptr_changes_target(obs, TARGET_PTR_ASSIST_OFFSET + 0, feat.ordered_entities) is True
    )
    # Selecting the already-targeted entity (add_mob at slot 1) does NOT trigger target change
    add_slot = [a.spawn_id for a in feat.ordered_entities].index(301)
    assert (
        target_ptr_changes_target(obs, TARGET_PTR_ENTITY_OFFSET + add_slot, feat.ordered_entities)
        is False
    )
    # Selecting a different entity DOES trigger target change
    other_slot = 1 - add_slot
    assert (
        target_ptr_changes_target(obs, TARGET_PTR_ENTITY_OFFSET + other_slot, feat.ordered_entities)
        is True
    )


def test_label_encoding_and_intent_decoding_roundtrip(tmp_path: Path) -> None:
    """Verify `FaceHeading` -> `Steer` mapping, `StickTarget` role behind-flag, and config JSON."""
    _, frames = make_trajectory_frames()
    face_frame = frames[2]  # FaceHeading + Clear + AttackOff
    feat = featurize_observation(face_frame.obs)
    labels = encode_frame_to_labels(face_frame, feat.ordered_entities, feat.ordered_group)
    assert labels.locomotion_mode == 1  # FaceHeading -> Steer
    assert labels.steer == pytest.approx((0.0, 0.0, 0.6))
    assert labels.target_ptr == TARGET_PTR_CLEAR
    assert labels.auto_attack == 2  # AttackOff
    assert labels.target_changed is True

    # Decoding StickTarget sets behind=True for MeleeDps and behind=False for Solo
    dps_intent = decode_actions_to_intent(
        face_frame.obs,
        feat.ordered_entities,
        feat.ordered_group,
        locomotion_mode=2,
        steer=(0.0, 0.0, 0.0),
        target_ptr=TARGET_PTR_NO_CHANGE,
        auto_attack=1,
        ability=1 + ABILITY_SLOTS.index("Backstab"),
        posture=0,
    )
    assert dps_intent.locomotion.kind == "StickTarget"
    assert dps_intent.locomotion.behind is True
    assert dps_intent.combat.auto_attack is True
    assert dps_intent.combat.ability == "Backstab"

    solo_obs = make_solo_obs()
    solo_feat = featurize_observation(solo_obs)
    solo_intent = decode_actions_to_intent(
        solo_obs,
        solo_feat.ordered_entities,
        solo_feat.ordered_group,
        locomotion_mode=2,
        steer=(0.0, 0.0, 0.0),
        target_ptr=TARGET_PTR_NO_CHANGE,
        auto_attack=0,
        ability=0,
        posture=0,
    )
    assert solo_intent.locomotion.kind == "StickTarget"
    assert solo_intent.locomotion.behind is False
    assert solo_intent.locomotion.desired_range == pytest.approx(14.0 * 0.8)

    # Config serialization
    cfg_path = tmp_path / "featurizer_config.json"
    FeaturizerConfig().save_json(cfg_path)
    assert cfg_path.exists()
    assert f'"self_dim": {SELF_DIM}' in cfg_path.read_text(encoding="utf-8")


def test_compute_action_masks_navmesh_off_masks_navigate_to_goal() -> None:
    """`NavigateToGoal` is masked whenever `navmesh_ready == False`."""
    obs = make_solo_obs(navmesh_ready=False)
    feat = featurize_observation(obs)
    masks = compute_action_masks(obs, feat.ordered_entities, feat.ordered_group)
    assert bool(masks.locomotion_mode[3]) is False
    assert bool(masks.locomotion_mode[0]) is True


def test_encode_labels_handles_unknown_select_and_non_phase1_ability() -> None:
    """Missing target select or non-Phase-1 ability encodes cleanly to -1 without crashing."""
    obs = make_solo_obs()
    feat = featurize_observation(obs)
    frame = TrajectoryFrame(
        schema_version=1,
        agent_id=0,
        session_id=1,
        control_epoch=1,
        episode_id=1,
        tick_id=0,
        episode_reset=True,
        recurrent_reset=True,
        fallback_tick=False,
        source=TrajectorySource(kind="Human"),
        obs=obs,
        intent=AgentIntent(
            locomotion=LocomotionIntent(kind="Idle"),
            combat=CombatIntent(
                target=TargetAction(kind="Select", spawn_id=9999, revision=99),
                ability="Forage",
            ),
        ),
    )
    labels = encode_frame_to_labels(frame, feat.ordered_entities, feat.ordered_group)
    assert labels.target_ptr == -1
    assert labels.ability == -1
    # Even when Select points outside the 24 entities (target_ptr == -1), target_changed is True!
    assert labels.target_changed is True

    # Re-selecting the already-current target does NOT count as a target change
    assert obs.target is not None
    same_frame = dataclasses.replace(
        frame,
        intent=AgentIntent(
            locomotion=LocomotionIntent(kind="Idle"),
            combat=CombatIntent(
                target=TargetAction(
                    kind="Select", spawn_id=obs.target.spawn_id, revision=obs.target.revision
                )
            ),
        ),
    )
    same_labels = encode_frame_to_labels(same_frame, feat.ordered_entities, feat.ordered_group)
    assert same_labels.target_changed is False

    # Off-list Assist also marks target_changed = True
    assist_frame = dataclasses.replace(
        frame,
        intent=AgentIntent(
            locomotion=LocomotionIntent(kind="Idle"),
            combat=CombatIntent(
                target=TargetAction(kind="Assist", member_spawn_id=9999, member_revision=1)
            ),
        ),
    )
    assist_labels = encode_frame_to_labels(assist_frame, feat.ordered_entities, feat.ordered_group)
    assert assist_labels.target_ptr == -1
    assert assist_labels.target_changed is True


def test_dmg_dealt_and_dmg_taken_scale_without_saturating_above_147() -> None:
    """`dmg_dealt` and `dmg_taken` use `log1p(x) / 2.0`, staying distinct above 147 damage."""
    obs_200 = dataclasses.replace(
        make_solo_obs(tick_ms=1000),
        events=(
            AgentEvent(
                kind="CombatHit", attacker_id=100, defender_id=201, damage=200, is_melee=True
            ),
            AgentEvent(
                kind="CombatHit", attacker_id=201, defender_id=100, damage=200, is_melee=True
            ),
        ),
    )
    obs_5000 = dataclasses.replace(
        make_solo_obs(tick_ms=1000),
        events=(
            AgentEvent(
                kind="CombatHit", attacker_id=100, defender_id=201, damage=5000, is_melee=True
            ),
            AgentEvent(
                kind="CombatHit", attacker_id=201, defender_id=100, damage=5000, is_melee=True
            ),
        ),
    )
    v200 = EventRingAccumulator().update(obs_200, reset=True)
    v5000 = EventRingAccumulator().update(obs_5000, reset=True)
    assert v200[0] == pytest.approx(math.log1p(200.0) / 2.0, rel=1e-5)
    assert v5000[0] == pytest.approx(math.log1p(5000.0) / 2.0, rel=1e-5)
    assert v200[0] < v5000[0] < 5.0
    assert v200[1] < v5000[1] < 5.0


def test_featurizer_config_scales_actually_control_normalization() -> None:
    """Changing `FeaturizerConfig` scales directly updates normalized feature values."""
    obs = make_solo_obs()
    f_default = featurize_observation(obs, config=FeaturizerConfig())
    f_halved = featurize_observation(
        obs, config=FeaturizerConfig(vel_scale=25.0, dist_scale=50.0, ray_scale=25.0)
    )
    # Self velocity (indices 7..9) doubles when vel_scale halves (50 -> 25)
    np.testing.assert_allclose(f_halved.self_vec[7:10], f_default.self_vec[7:10] * 2.0, rtol=1e-5)
    # Entity distance/dist_scale (entity col 13) doubles when dist_scale halves
    assert f_halved.entities[0, 13] == pytest.approx(f_default.entities[0, 13] * 2.0, rel=1e-5)


def test_taunt_and_strikes_require_melee_range_while_mend_and_bind_wound_do_not() -> None:
    """Strikes and Taunt are masked outside melee range; Mend and BindWound remain unmasked."""
    obs = make_solo_obs()
    assert obs.target is not None
    far_target = dataclasses.replace(obs.target, in_melee_range=False)
    far_obs = dataclasses.replace(
        obs,
        target=far_target,
        nearby=(far_target,),
        self_state=dataclasses.replace(
            obs.self_state, abilities=make_abilities(ready=("Kick", "Taunt", "Mend", "BindWound"))
        ),
    )
    masks_far = featurize_observation(far_obs).masks
    assert bool(masks_far.ability[1 + ABILITY_SLOTS.index("Kick")]) is False
    assert bool(masks_far.ability[1 + ABILITY_SLOTS.index("Taunt")]) is False
    assert bool(masks_far.ability[1 + ABILITY_SLOTS.index("Mend")]) is True
    assert bool(masks_far.ability[1 + ABILITY_SLOTS.index("BindWound")]) is True

    near_target = dataclasses.replace(obs.target, in_melee_range=True)
    near_obs = dataclasses.replace(far_obs, target=near_target, nearby=(near_target,))
    masks_near = featurize_observation(near_obs).masks
    assert bool(masks_near.ability[1 + ABILITY_SLOTS.index("Kick")]) is True
    assert bool(masks_near.ability[1 + ABILITY_SLOTS.index("Taunt")]) is True


def test_stuck_input_blanked_by_default_and_roundtrips_config(tmp_path: Path) -> None:
    """Default `mask_stuck=True` blanks `stuck` identically on solo and group inputs."""
    assert FeaturizerConfig().mask_stuck is True

    for base_obs in (make_solo_obs(), make_group_obs()):
        obs_off = dataclasses.replace(
            base_obs, self_state=dataclasses.replace(base_obs.self_state, stuck=False)
        )
        obs_on = dataclasses.replace(
            base_obs, self_state=dataclasses.replace(base_obs.self_state, stuck=True)
        )
        f_off = featurize_observation(obs_off)
        f_on = featurize_observation(obs_on)
        assert f_off.self_vec[6] == 0.0
        assert f_on.self_vec[6] == 0.0
        np.testing.assert_array_equal(f_off.self_vec, f_on.self_vec)
        np.testing.assert_array_equal(f_off.entities, f_on.entities)
        np.testing.assert_array_equal(f_off.group, f_on.group)

        # Explicit opt-out restores the raw stuck bit (proving mask_stuck controls index 6)
        unmasked_cfg = FeaturizerConfig(mask_stuck=False)
        assert featurize_observation(obs_off, config=unmasked_cfg).self_vec[6] == 0.0
        assert featurize_observation(obs_on, config=unmasked_cfg).self_vec[6] == 1.0

    # JSON round-trip preserves mask_stuck for both True and False
    for flag in (True, False):
        cfg_path = tmp_path / f"fcfg_{flag}.json"
        FeaturizerConfig(mask_stuck=flag).save_json(cfg_path)
        assert FeaturizerConfig.load_json(cfg_path).mask_stuck is flag


def test_old_or_mismatched_featurizer_version_checkpoints_are_refused(tmp_path: Path) -> None:
    """Old checkpoints without the current featurizer_version or dimensions are refused."""
    from eq_agent_trainer.featurizer import FEATURIZER_VERSION
    from eq_agent_trainer.model import load_policy_weights, save_policy_weights

    # Missing or old featurizer_version is rejected by FeaturizerConfig.from_dict
    old_missing_ver = FeaturizerConfig().to_dict()
    del old_missing_ver["featurizer_version"]
    with pytest.raises(ValueError, match="featurizer_version"):
        FeaturizerConfig.from_dict(old_missing_ver)

    old_v1 = {**FeaturizerConfig().to_dict(), "featurizer_version": FEATURIZER_VERSION - 1}
    with pytest.raises(ValueError, match="featurizer_version"):
        FeaturizerConfig.from_dict(old_v1)

    bad_dims = {**FeaturizerConfig().to_dict(), "self_dim": SELF_DIM - 1}
    with pytest.raises(ValueError, match="Incompatible featurizer dimensions"):
        FeaturizerConfig.from_dict(bad_dims)

    # Bare weights without any featurizer_config are refused by both loaders
    weights = TacticalPolicyNet().state_dict()
    bare_path = tmp_path / "bare.pt"
    torch.save(weights, bare_path)
    with pytest.raises(ValueError, match="featurizer_config"):
        load_engine_from_checkpoint(bare_path, device="cpu")
    with pytest.raises(ValueError, match="featurizer_config"):
        load_policy_weights(TacticalPolicyNet(), bare_path)

    # Old-version envelope is refused
    old_ckpt = tmp_path / "old_v1.pt"
    torch.save({"policy_version": 1, "featurizer_config": old_v1, "state_dict": weights}, old_ckpt)
    with pytest.raises(ValueError, match="featurizer_version"):
        load_engine_from_checkpoint(old_ckpt, device="cpu")

    # Current version round-trips cleanly with both mask_stuck=True and mask_stuck=False
    for flag in (True, False):
        valid_path = tmp_path / f"v{FEATURIZER_VERSION}_{flag}.pt"
        save_policy_weights(
            TacticalPolicyNet(),
            valid_path,
            policy_version=1,
            featurizer_config=FeaturizerConfig(mask_stuck=flag),
        )
        engine = load_engine_from_checkpoint(valid_path, device="cpu")
        assert engine.featurizer_config.featurizer_version == FEATURIZER_VERSION
        assert engine.featurizer_config.mask_stuck is flag
    fresh = load_engine_from_checkpoint(None, device="cpu")
    assert fresh.featurizer_config.mask_stuck is True


def test_combat_recency_features_never_seen_cap_reset_and_same_tick_order() -> None:
    """Verify never-seen encoding, 10 s cap, goal-change persistence, reset causes, and order."""
    from eq_agent_trainer.contract import (
        ActionOutcome,
        ActionOutcomeStage,
        AgentEvent,
        GoalDirective,
    )
    from eq_agent_trainer.featurizer import EventRingAccumulator, should_reset_combat_memory
    from tests.synthetic_fixtures import make_actor, make_group_obs

    def _obs(
        tick_ms: int,
        *,
        events: tuple[AgentEvent, ...] = (),
        outcomes: tuple[ActionOutcome, ...] = (),
        goal: GoalDirective | None = None,
        zone: str = "ecommons",
        admission_id: int = 1,
        self_posture: str = "Standing",
        mob_hit_me: bool = False,
        mob_vel: tuple[float, float, float] = (0.0, 0.0, 0.0),
    ):
        base = make_group_obs(tick_ms=tick_ms)
        mob_a = make_actor(
            spawn_id=501,
            revision=1,
            pos=(10.0, 20.0, 0.0),
            vel=mob_vel,
            distance=10.0,
            hp_pct=80,
            is_hitting_me=mob_hit_me,
        )
        mob_b = make_actor(
            spawn_id=502,
            revision=1,
            pos=(20.0, 20.0, 0.0),
            distance=12.0,
            hp_pct=60,
        )
        return dataclasses.replace(
            base,
            zone=zone,
            admission_id=admission_id,
            goal=goal or GoalDirective(kind="HoldCamp", x=0.0, y=0.0, z=0.0, role="MainTank"),
            self_state=dataclasses.replace(
                base.self_state,
                pos=(0.0, 20.0, 0.0),
                vel=(8.0, 0.0, 0.0),
                level=30,
                posture=self_posture,
            ),
            target=mob_a,
            nearby=(mob_a, mob_b),
            events=events,
            action_outcomes=outcomes,
        )

    # 1. Start of run: every time feature is "never" (seen=0, age=0), not "long ago"
    ring = EventRingAccumulator()
    o0 = _obs(1000, mob_vel=(5.0, 0.0, 0.0))
    f0 = featurize_observation(o0, event_ring=ring, reset_event_ring=True)
    assert f0.self_vec[114] == pytest.approx(30.0 / 60.0)  # self_level
    assert tuple(f0.self_vec[115:118]) == (0.0, 0.0, 0.0)  # npc_hit_group never seen
    assert f0.self_vec[118] == 1.0 and f0.self_vec[119] == 0.0  # target_held just started
    assert tuple(f0.self_vec[120:125]) == (0.0, 0.0, 0.0, 0.0, 0.0)  # pending/conf/goal never
    # Outward velocity > 0 even though player vel=(8,0) is faster than mob vel=(5,0) (closing!)
    assert f0.entities[0, 46] == pytest.approx(5.0 / 50.0)
    assert tuple(f0.entities[0, 47:54]) == (0.0,) * 7
    assert tuple(f0.entities[1, 47:54]) == (0.0,) * 7

    # 2. Same-tick hits in BOTH orders produce identical features; damage shield ignored
    helper_m = next(m for m in o0.group if m.spawn_id is not None and m.revision is not None)
    helper_id = int(helper_m.spawn_id)
    helper_rev = int(helper_m.revision)
    ev_help = AgentEvent(
        kind="CombatHit",
        attacker_id=helper_id,
        defender_id=502,
        damage=0,
        is_melee=True,
        is_damage_shield=False,
    )
    ev_npc = AgentEvent(
        kind="CombatHit",
        attacker_id=501,
        defender_id=helper_id,
        damage=15,
        is_melee=True,
        is_damage_shield=False,
    )
    ev_ds = AgentEvent(
        kind="CombatHit",
        attacker_id=502,
        defender_id=helper_id,
        damage=4,
        is_melee=False,
        is_damage_shield=True,
    )
    ring_a = EventRingAccumulator()
    ring_b = EventRingAccumulator()
    featurize_observation(o0, event_ring=ring_a, reset_event_ring=True)
    featurize_observation(o0, event_ring=ring_b, reset_event_ring=True)
    fa = featurize_observation(
        _obs(1100, events=(ev_help, ev_npc, ev_ds), mob_hit_me=True), event_ring=ring_a
    )
    fb = featurize_observation(
        _obs(1100, events=(ev_ds, ev_npc, ev_help), mob_hit_me=True), event_ring=ring_b
    )
    np.testing.assert_array_equal(fa.self_vec, fb.self_vec)
    np.testing.assert_array_equal(fa.entities, fb.entities)
    assert tuple(fa.self_vec[115:118]) == (1.0, 0.0, 1.0)  # npc_hit_group seen, age=0, within_2s=1
    assert tuple(fa.entities[1, 47:50]) == (1.0, 0.0, 1.0)  # helper swung at mob_b (slot 1)
    assert tuple(fa.entities[0, 52:54]) == (1.0, 0.0)  # mob_a hit_me seen, age=0

    # 3. Goal change does NOT reset combat recency, and starts goal_changed_age at 0
    o_goal = _obs(
        1200,
        goal=GoalDirective(
            kind="AssistMember",
            member_spawn_id=helper_id,
            member_revision=helper_rev,
            role="MeleeDps",
        ),
        outcomes=(
            ActionOutcome(
                origin_tick_id=1,
                head="Target",
                stage=ActionOutcomeStage(kind="Confirmed", confirmation="TargetChanged"),
            ),
        ),
    )
    assert not should_reset_combat_memory(
        _obs(1100), o_goal, same_session=True, episode_reset=True, recurrent_reset=True
    )
    fg = featurize_observation(o_goal, event_ring=ring_a, reset_event_ring=False)
    assert fg.self_vec[115] == 1.0 and fg.self_vec[116] == pytest.approx(0.1 / 10.0)
    assert fg.self_vec[121] == 1.0 and fg.self_vec[122] == 0.0  # target_confirmed
    assert fg.self_vec[123] == 1.0 and fg.self_vec[124] == 0.0  # goal_changed just happened
    assert fg.entities[1, 47] == 1.0 and fg.entities[1, 48] == pytest.approx(0.1 / 10.0)
    assert fg.entities[1, 50] == 1.0 and fg.entities[1, 51] == pytest.approx(0.1 / 10.0)

    # 4. Times advance smoothly across 2s/5s boundaries and cap at 10 s (never > 1.0)
    for t_ms in range(1300, 14200, 100):
        f_step = featurize_observation(_obs(t_ms, goal=o_goal.goal), event_ring=ring_a)
    assert tuple(f_step.self_vec[115:118]) == (1.0, 1.0, 0.0)
    assert tuple(f_step.entities[1, 47:50]) == (1.0, 1.0, 0.0)
    assert tuple(f_step.self_vec[123:125]) == (1.0, 1.0)

    # 5. Gap, zone change, and death ALL reset times cleanly back to "never" (seen=0, age=0)
    for label, nxt in (
        ("gap", _obs(19000, goal=o_goal.goal)),
        ("zone", _obs(14300, goal=o_goal.goal, zone="nro", admission_id=2)),
        ("death", _obs(14300, goal=o_goal.goal, self_posture="Dead")),
    ):
        assert should_reset_combat_memory(_obs(14100, goal=o_goal.goal), nxt), label
        r_copy = EventRingAccumulator()
        featurize_observation(o0, event_ring=r_copy, reset_event_ring=True)
        featurize_observation(_obs(1100, events=(ev_help, ev_npc)), event_ring=r_copy)
        f_rst = featurize_observation(
            nxt,
            event_ring=r_copy,
            reset_event_ring=should_reset_combat_memory(_obs(1100), nxt),
        )
        assert tuple(f_rst.self_vec[115:118]) == (0.0, 0.0, 0.0), label
        assert tuple(f_rst.self_vec[123:125]) == (0.0, 0.0), label
        assert tuple(f_rst.entities[1, 47:50]) == (0.0, 0.0, 0.0), label


def test_an_answered_consider_no_longer_counts_as_a_pending_target_change() -> None:
    """Every answer to a `Target` request ends the wait, whatever it confirms."""
    from eq_agent_trainer.contract import ActionOutcome, ActionOutcomeStage
    from tests.synthetic_fixtures import make_group_obs

    answers = (
        ActionOutcomeStage(kind="Confirmed", confirmation="Considered"),
        ActionOutcomeStage(kind="Confirmed", confirmation="TargetChanged"),
        ActionOutcomeStage(kind="Failed", feedback="TargetDead"),
        ActionOutcomeStage(kind="TimedOut"),
    )
    for answer in answers:
        ring = EventRingAccumulator()
        pending = []
        for tick_ms, stage in (
            (1000, None),
            (1100, ActionOutcomeStage(kind="Sent", command_seq=1)),
            (1200, answer),
            (1300, None),
        ):
            outcomes = (
                ()
                if stage is None
                else (ActionOutcome(origin_tick_id=5, head="Target", stage=stage),)
            )
            ring.update(
                dataclasses.replace(make_group_obs(tick_ms=tick_ms), action_outcomes=outcomes)
            )
            pending.append(ring.self_recency_features(tick_ms)[5])
        assert pending == [0.0, 1.0, 0.0, 0.0], answer
        confirmed = answer.confirmation == "TargetChanged"
        assert ring.self_recency_features(1300)[6] == float(confirmed), answer


def test_helper_memory_counts_the_same_members_as_the_target_rule() -> None:
    """A swing counts only from a member the rule accepts, as in `arbitrate.rs::member`."""
    from eq_agent_trainer.contract import AgentEvent, GoalDirective
    from eq_agent_trainer.targeting import TankFocus
    from tests.synthetic_fixtures import make_actor, make_group_obs

    base = make_group_obs(tick_ms=1000)
    member = next(m for m in base.group if m.spawn_id is not None and m.revision is not None)
    mob = make_actor(spawn_id=601, revision=1)
    seen = make_actor(spawn_id=member.spawn_id, revision=member.revision, kind="Player")
    own = dataclasses.replace(member, spawn_id=base.self_state.spawn_id, roster_index=5)
    cases = (
        ("out of view", member.spawn_id, (), base.group, True),
        ("alive in view", member.spawn_id, (seen,), base.group, True),
        (
            "dead in view",
            member.spawn_id,
            (dataclasses.replace(seen, posture="Dead"),),
            base.group,
            False,
        ),
        (
            "another revision in view",
            member.spawn_id,
            (dataclasses.replace(seen, revision=seen.revision + 1),),
            base.group,
            False,
        ),
        ("own swing", own.spawn_id, (), (*base.group, own), False),
    )
    for label, attacker, actors, group, counts in cases:
        obs = dataclasses.replace(
            base,
            goal=GoalDirective(kind="HoldCamp", x=0.0, y=0.0, z=0.0, role="MainTank"),
            target=mob,
            nearby=(mob, *actors),
            group=group,
            events=(
                AgentEvent(
                    kind="CombatHit", attacker_id=attacker, defender_id=601, damage=5, is_melee=True
                ),
            ),
        )
        ring, focus = EventRingAccumulator(), TankFocus()
        ring.update(obs)
        focus.observe(obs)
        assert bool(focus.swings) is counts, label
        assert ring.entity_recency_features((601, 1), 1000)[0] == float(counts), label
