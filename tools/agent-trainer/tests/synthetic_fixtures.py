"""Synthetic Section 6 fixtures matching `crates/eq-client-agent`."""

from __future__ import annotations

import math

from eq_agent_trainer.constants import ABILITY_SLOTS, OBS_SCHEMA_VERSION, PROTOCOL_VERSION
from eq_agent_trainer.contract import (
    AbilityState,
    ActionBatch,
    ActionOutcome,
    ActionOutcomeStage,
    ActorObs,
    AgentActionReply,
    AgentEvent,
    AgentIntent,
    AgentObservation,
    AgentStepInput,
    CampFilter,
    CombatIntent,
    CombatOverflowAction,
    ConColorValue,
    GoalDirective,
    GroupMemberObs,
    LocomotionIntent,
    NavHintObs,
    PendingInviteObs,
    SelfObs,
    SocialAction,
    TargetAction,
    TickBatch,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)


def make_abilities(
    *,
    ready: tuple[str, ...] = ("Kick", "Bash", "Taunt"),
    on_cooldown: dict[str, int] | None = None,
) -> tuple[AbilityState, ...]:
    """Build the 12 canonical Phase 1 melee `AbilityState` entries."""
    cd = on_cooldown or {"FlyingKick": 4500}
    out: list[AbilityState] = []
    for name in ABILITY_SLOTS:
        if name in ready:
            out.append(AbilityState(ability=name, has_skill=True, ready=True, remaining_ms=0))
        elif name in cd:
            out.append(
                AbilityState(ability=name, has_skill=True, ready=False, remaining_ms=cd[name])
            )
        else:
            out.append(AbilityState(ability=name, has_skill=False, ready=False, remaining_ms=0))
    return tuple(out)


_DEFAULT_BLUE_CON = ConColorValue("Blue")


def make_actor(
    *,
    spawn_id: int = 200,
    revision: int = 1,
    kind: str = "Npc",
    name: str = "",
    level: int | None = 12,
    con_known: bool = True,
    con_color: ConColorValue | None = _DEFAULT_BLUE_CON,
    hostility: str = "Hostile",
    attackable: bool = True,
    goal_authorized: bool = True,
    hp_pct: int | None = 85,
    pos: tuple[float, float, float] = (10.0, 20.0, 0.0),
    vel: tuple[float, float, float] = (-2.0, 1.0, 0.0),
    heading: float = 256.0,
    body_radius: float = 4.0,
    in_melee_range: bool = True,
    melee_reach: float = 14.0,
    distance: float = 10.0,
    rel_bearing: float = 0.15,
    target_facing_rel: float = 0.2,
    posture: str = "Standing",
    is_group_member: bool = False,
    is_hitting_me: bool = False,
    hitting_group_member: int | None = None,
) -> ActorObs:
    return ActorObs(
        spawn_id=spawn_id,
        revision=revision,
        kind=kind,  # type: ignore[arg-type]
        name=name,
        level=level,
        con_known=con_known,
        con_color=con_color,
        hostility=hostility,  # type: ignore[arg-type]
        attackable=attackable,
        goal_authorized=goal_authorized,
        hp_pct=hp_pct,
        pos=pos,
        vel=vel,
        heading=heading,
        body_radius=body_radius,
        in_melee_range=in_melee_range,
        melee_reach=melee_reach,
        distance=distance,
        rel_bearing=rel_bearing,
        target_facing_rel=target_facing_rel,
        posture=posture,  # type: ignore[arg-type]
        is_group_member=is_group_member,
        is_hitting_me=is_hitting_me,
        hitting_group_member=hitting_group_member,
    )


def make_solo_obs(
    *,
    tick_ms: int = 1000,
    heading: float = 64.0,
    auto_attack_on: bool = False,
    posture: str = "Standing",
    stunned: bool = False,
    navmesh_ready: bool = True,
) -> AgentObservation:
    """Build a realistic solo `HoldCamp` observation."""
    mob_target = make_actor(
        spawn_id=201,
        revision=3,
        pos=(12.0, 26.0, 1.0),
        vel=(-1.5, -2.0, 0.0),
        distance=math.hypot(2.0, 6.0),
        rel_bearing=0.25,
        target_facing_rel=0.1,
        in_melee_range=True,
        melee_reach=14.0,
        is_hitting_me=True,
    )
    neutral_npc = make_actor(
        spawn_id=202,
        revision=1,
        con_known=True,
        con_color=ConColorValue("White"),
        hostility="Neutral",
        attackable=False,
        goal_authorized=False,
        hp_pct=100,
        pos=(30.0, 45.0, 0.0),
        vel=(0.0, 0.0, 0.0),
        distance=32.0,
        rel_bearing=-0.8,
        target_facing_rel=math.pi,
        in_melee_range=False,
    )
    return AgentObservation(
        schema_version=OBS_SCHEMA_VERSION,
        tick_ms=tick_ms,
        admission_id=7,
        zone="qeynos2",
        goal=GoalDirective(
            kind="HoldCamp",
            x=15.0,
            y=25.0,
            z=0.0,
            radius=40.0,
            role="Solo",
            camp_filter=CampFilter(
                allow_neutral=False,
                max_con_color=ConColorValue("White"),
                allowed_names=("a gnoll pup",),
                excluded_names=("Guard Cheslin",),
            ),
        ),
        goal_has_live_target=True,
        self_state=SelfObs(
            spawn_id=100,
            level=12,
            class_id=1,
            pos=(10.0, 20.0, 0.0),
            vel=(3.0, 4.0, 0.0),
            heading=heading,
            posture=posture,  # type: ignore[arg-type]
            stunned=stunned,
            unconscious=False,
            stuck=False,
            hp_pct=88,
            hp_cur=440,
            hp_max=500,
            endurance_pct=92,
            auto_attack_on=auto_attack_on,
            abilities=make_abilities(),
            buff_ids=((278, 180000),),
        ),
        target=mob_target,
        nearby=(mob_target, neutral_npc),
        group=(),
        pending_invite=None,
        nav_hint=NavHintObs(
            navmesh_ready=navmesh_ready,
            target_reachable=True,
            target_los=True,
            clearance_rays=(50.0, 45.0, 20.0, 12.0, 50.0, 50.0, 35.0, 48.0),
        ),
        events=(
            AgentEvent(
                kind="CombatHit", attacker_id=100, defender_id=201, damage=24, is_melee=True
            ),
            AgentEvent(kind="ActionFeedback", feedback="TooFarAway"),
        ),
        action_outcomes=(
            ActionOutcome(
                origin_tick_id=9,
                head="Ability",
                stage=ActionOutcomeStage(kind="Confirmed", confirmation="AbilityStarted"),
            ),
        ),
    )


def make_group_obs(*, tick_ms: int = 2000) -> AgentObservation:
    """Build a group `AssistMember` observation with shuffled roster order."""
    tank_actor = make_actor(
        spawn_id=101,
        revision=2,
        kind="Player",
        level=20,
        con_known=False,
        con_color=None,
        hostility="Friendly",
        attackable=False,
        goal_authorized=False,
        hp_pct=90,
        pos=(20.0, 30.0, 0.0),
        vel=(0.0, 0.0, 0.0),
        distance=14.14,
        rel_bearing=0.3,
        target_facing_rel=1.5,
        in_melee_range=False,
        is_group_member=True,
    )
    add_mob = make_actor(
        spawn_id=301,
        revision=5,
        kind="Npc",
        level=19,
        con_known=True,
        con_color=ConColorValue("Other", 99),
        hostility="Hostile",
        attackable=True,
        goal_authorized=True,
        hp_pct=65,
        pos=(22.0, 31.0, 0.5),
        vel=(1.0, -0.5, 0.0),
        distance=16.0,
        rel_bearing=0.35,
        target_facing_rel=-2.6,
        in_melee_range=True,
        hitting_group_member=105,
    )
    group = (
        GroupMemberObs(
            roster_index=3,
            name="",
            spawn_id=None,
            revision=None,
            class_id=2,
            hp_pct=None,
            pos=None,
            distance=None,
            is_leader=False,
        ),
        GroupMemberObs(
            roster_index=1,
            name="",
            spawn_id=105,
            revision=4,
            class_id=9,
            hp_pct=72,
            pos=(15.0, 28.0, 0.0),
            distance=9.4,
            is_leader=False,
        ),
        GroupMemberObs(
            roster_index=2,
            name="",
            spawn_id=101,
            revision=2,
            class_id=1,
            hp_pct=90,
            pos=(20.0, 30.0, 0.0),
            distance=14.14,
            is_leader=True,
        ),
        GroupMemberObs(
            roster_index=4,
            name="",
            spawn_id=102,
            revision=1,
            class_id=7,
            hp_pct=100,
            pos=(18.0, 22.0, 0.0),
            distance=8.2,
            is_leader=False,
        ),
        GroupMemberObs(
            roster_index=0,
            name="",
            spawn_id=None,
            revision=None,
            class_id=10,
            hp_pct=None,
            pos=None,
            distance=None,
            is_leader=False,
        ),
    )
    return AgentObservation(
        schema_version=OBS_SCHEMA_VERSION,
        tick_ms=tick_ms,
        admission_id=11,
        zone="unrest",
        goal=GoalDirective(
            kind="AssistMember",
            member_spawn_id=101,
            member_revision=2,
            role="MeleeDps",
        ),
        goal_has_live_target=True,
        self_state=SelfObs(
            spawn_id=100,
            level=20,
            class_id=9,
            pos=(10.0, 20.0, 0.0),
            vel=(0.0, 5.0, 0.0),
            heading=128.0,
            posture="Standing",
            stunned=False,
            unconscious=False,
            stuck=False,
            hp_pct=95,
            hp_cur=None,
            hp_max=None,
            endurance_pct=None,
            auto_attack_on=True,
            abilities=make_abilities(ready=("Backstab", "Kick", "Mend")),
            buff_ids=(),
        ),
        target=add_mob,
        nearby=(tank_actor, add_mob),
        group=group,
        pending_invite=PendingInviteObs(invitation_id=42, inviter=""),
        nav_hint=NavHintObs(
            navmesh_ready=True,
            target_reachable=None,
            target_los=True,
            clearance_rays=(25.0, 25.0, 25.0, 25.0, 25.0, 25.0, 25.0, 25.0),
        ),
        events=(AgentEvent(kind="ActorDied", spawn_id=300, was_target=True),),
        action_outcomes=(
            ActionOutcome(
                origin_tick_id=19,
                head="AutoAttack",
                stage=ActionOutcomeStage(kind="Rejected", reason="TargetPendingConfirmation"),
            ),
            ActionOutcome(
                origin_tick_id=18,
                head="Target",
                stage=ActionOutcomeStage(kind="Sent", command_seq=77),
            ),
            ActionOutcome(
                origin_tick_id=17,
                head="Ability",
                stage=ActionOutcomeStage(kind="Failed", feedback="CannotSeeTarget"),
            ),
            ActionOutcome(
                origin_tick_id=16,
                head="Social",
                stage=ActionOutcomeStage(kind="TimedOut"),
            ),
        ),
    )


def make_tick_and_action_batches() -> tuple[TickBatch, ActionBatch]:
    """Build synthetic `TickBatch` and `ActionBatch` covering concurrent intents."""
    solo = make_solo_obs(tick_ms=1000)
    group = make_group_obs(tick_ms=1000)
    tick_batch = TickBatch(
        protocol_version=PROTOCOL_VERSION,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=55,
        steps=(
            AgentStepInput(
                agent_id=0,
                session_id=1001,
                control_epoch=3,
                episode_id=1,
                tick_id=55,
                episode_reset=False,
                recurrent_reset=False,
                prev_tick_fallback=False,
                obs=solo,
            ),
            AgentStepInput(
                agent_id=1,
                session_id=1002,
                control_epoch=7,
                episode_id=2,
                tick_id=55,
                episode_reset=False,
                recurrent_reset=True,
                prev_tick_fallback=True,
                obs=group,
            ),
        ),
    )
    action_batch = ActionBatch(
        protocol_version=PROTOCOL_VERSION,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=55,
        actions=(
            AgentActionReply(
                agent_id=0,
                session_id=1001,
                control_epoch=3,
                tick_id=55,
                policy_version=4,
                intent=AgentIntent(
                    locomotion=LocomotionIntent(kind="Steer", forward=0.75, strafe=-0.25, turn=0.1),
                    combat=CombatIntent(
                        target=None, auto_attack=True, ability="Kick", posture=None
                    ),
                    social=(),
                ),
            ),
            AgentActionReply(
                agent_id=1,
                session_id=1002,
                control_epoch=7,
                tick_id=55,
                policy_version=4,
                intent=AgentIntent(
                    locomotion=LocomotionIntent(
                        kind="StickTarget",
                        spawn_id=301,
                        revision=5,
                        desired_range=11.2,
                        behind=True,
                    ),
                    combat=CombatIntent(
                        target=TargetAction(kind="Assist", member_spawn_id=101, member_revision=2),
                        auto_attack=False,
                        ability=None,
                        posture=None,
                    ),
                    social=(SocialAction(kind="GroupAccept", invitation_id=42),),
                ),
            ),
        ),
    )
    return tick_batch, action_batch


def make_trajectory_frames() -> tuple[TrajectoryFileHeader, list[TrajectoryFrame]]:
    """Build a multi-frame trajectory spanning `Model`, `HumanTakeover`, and `Heuristic`."""
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Graphical",
    )
    obs0 = make_solo_obs(tick_ms=1000)
    obs1 = make_solo_obs(tick_ms=1100, auto_attack_on=True)
    obs2 = make_group_obs(tick_ms=1200)
    frames = [
        TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=0,
            session_id=1001,
            control_epoch=1,
            episode_id=1,
            tick_id=0,
            episode_reset=True,
            recurrent_reset=True,
            fallback_tick=False,
            source=TrajectorySource(kind="Model", model_id="bc_v1"),
            obs=obs0,
            intent=AgentIntent(
                locomotion=LocomotionIntent(
                    kind="NavigateTo", x=15.0, y=25.0, z=0.0, stop_radius=4.0
                ),
                combat=CombatIntent(target=TargetAction(kind="Consider", spawn_id=201, revision=3)),
                social=(),
            ),
            extra_human_actions=(),
            applied_steer=(0.8, 0.0, 0.05),
            action_outcomes=(),
        ),
        TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=0,
            session_id=1001,
            control_epoch=2,
            episode_id=1,
            tick_id=1,
            episode_reset=False,
            recurrent_reset=False,
            fallback_tick=False,
            source=TrajectorySource(kind="HumanTakeover"),
            obs=obs1,
            intent=AgentIntent(
                locomotion=LocomotionIntent(kind="Steer", forward=0.5, strafe=0.2, turn=-0.4),
                combat=CombatIntent(auto_attack=True, ability="Kick"),
                social=(),
            ),
            extra_human_actions=(
                CombatOverflowAction(kind="Ability", ability="Bash"),
                CombatOverflowAction(kind="Posture", posture="Stand"),
            ),
            applied_steer=(0.5, 0.2, -0.4),
            action_outcomes=obs1.action_outcomes,
        ),
        TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=0,
            session_id=1001,
            control_epoch=3,
            episode_id=1,
            tick_id=2,
            episode_reset=False,
            recurrent_reset=True,
            fallback_tick=True,
            source=TrajectorySource(kind="Heuristic"),
            obs=obs2,
            intent=AgentIntent(
                locomotion=LocomotionIntent(kind="FaceHeading", heading=128.0),
                combat=CombatIntent(target=TargetAction(kind="Clear"), auto_attack=False),
                social=(SocialAction(kind="GroupDisband"),),
            ),
            extra_human_actions=(),
            applied_steer=(0.0, 0.0, 0.6),
            action_outcomes=obs2.action_outcomes,
        ),
    ]
    return header, frames
