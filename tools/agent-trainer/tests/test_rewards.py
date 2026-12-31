"""Unit tests verifying shaped reward economics, dynamic max HP, and old-goal potential shaping."""

from __future__ import annotations

import dataclasses
import math

import pytest

from eq_agent_trainer.contract import (
    AgentEvent,
    AgentObservation,
    CampFilter,
    GoalDirective,
)
from eq_agent_trainer.rewards import GAMMA_DEFAULT, RewardEngine
from tests.synthetic_fixtures import make_actor, make_group_obs, make_solo_obs


def _simulate_fight(
    *,
    role: str,
    ticks: int,
    target_max_hp: int = 1000,
    self_max_hp: int = 500,
    self_hp_lost_frac: float = 0.0,
    aggro_loss_ticks: int = 0,
    rear_arc: bool = False,
    engages: bool = True,
) -> float:
    """Simulate a discounted return (`gamma = 0.998`) for a role scenario using `RewardEngine`."""
    engine = RewardEngine(gamma=GAMMA_DEFAULT)
    base = make_group_obs() if role in ("MainTank", "MeleeDps") else make_solo_obs()
    goal = GoalDirective(
        kind="HoldCamp",
        x=10.0,
        y=20.0,
        z=0.0,
        radius=50.0,
        role=role,  # type: ignore[arg-type]
        camp_filter=CampFilter(),
    )
    target = make_actor(
        spawn_id=301,
        revision=1,
        level=12,
        hp_pct=100,
        pos=(10.0, 20.0, 0.0),
        attackable=True,
        goal_authorized=True,
        target_facing_rel=(2.8 if rear_arc else 0.1),
        is_hitting_me=False,
        hitting_group_member=None,
    )
    self_s = dataclasses.replace(
        base.self_state,
        pos=(10.0, 20.0, 0.0),
        vel=(0.0, 0.0, 0.0),
        hp_pct=100,
        hp_cur=self_max_hp,
        hp_max=self_max_hp,
    )
    prev_obs = dataclasses.replace(
        base,
        goal=goal,
        goal_has_live_target=True,
        self_state=self_s,
        target=target,
        nearby=(target,),
        events=(),
        action_outcomes=(),
    )

    dmg_per_tick = target_max_hp / ticks if engages else 0.0
    self_dmg_per_tick = (self_max_hp * self_hp_lost_frac) / ticks if engages else 0.0
    # Seed dynamic HP estimate on tick 0 via exact initial max HP so simulated damage matches 100%
    cum_dmg = 0.0
    cum_self_dmg = 0.0
    total_return = 0.0
    discount = 1.0

    for t in range(ticks):
        events: list[AgentEvent] = []
        if engages:
            prev_int = int(round(cum_dmg))
            cum_dmg += dmg_per_tick
            hit = int(round(cum_dmg)) - prev_int
            if hit > 0:
                events.append(
                    AgentEvent(
                        kind="CombatHit",
                        attacker_id=self_s.spawn_id,
                        defender_id=target.spawn_id,
                        damage=hit,
                        is_melee=True,
                    )
                )
            prev_self_int = int(round(cum_self_dmg))
            cum_self_dmg += self_dmg_per_tick
            taken = int(round(cum_self_dmg)) - prev_self_int
            if taken > 0:
                events.append(
                    AgentEvent(
                        kind="CombatHit",
                        attacker_id=target.spawn_id,
                        defender_id=self_s.spawn_id,
                        damage=taken,
                        is_melee=True,
                    )
                )
            if t == ticks - 1:
                events.append(
                    AgentEvent(kind="ActorDied", spawn_id=target.spawn_id, was_target=True)
                )

        mob_hp_pct = max(0, int(round(100.0 * (1.0 - cum_dmg / target_max_hp))))
        self_hp_pct = max(1, int(round(100.0 * (1.0 - cum_self_dmg / self_max_hp))))
        lost_aggro = t < aggro_loss_ticks
        curr_target = dataclasses.replace(
            target,
            hp_pct=mob_hp_pct,
            hitting_group_member=(105 if (role == "MainTank" and lost_aggro) else None),
            is_hitting_me=(role == "MeleeDps" and lost_aggro),
        )
        curr_obs = dataclasses.replace(
            prev_obs,
            tick_ms=1000 + (t + 1) * 100,
            goal_has_live_target=(not engages) or (t < ticks - 1),
            self_state=dataclasses.replace(self_s, hp_pct=self_hp_pct),
            target=curr_target,
            nearby=(curr_target,),
            events=tuple(events),
            action_outcomes=(),
        )
        r = engine.step(prev_obs, curr_obs)
        total_return += discount * r.total
        discount *= GAMMA_DEFAULT
        prev_obs = curr_obs

    return total_return


@pytest.mark.parametrize("role", ["Solo", "MainTank", "MeleeDps"])
def test_every_role_prefers_fast_kill_over_slow_kill_over_never_engaging(role: str) -> None:
    """Verify fast kill > 60 s / 40% HP kill > never engages for every role."""
    rear = role == "MeleeDps"
    fast_clean = _simulate_fight(role=role, ticks=150, self_hp_lost_frac=0.0, rear_arc=rear)
    slow_bloody = _simulate_fight(
        role=role,
        ticks=600,
        self_hp_lost_frac=0.40,
        aggro_loss_ticks=(15 if role == "MainTank" else 0),
        rear_arc=rear,
    )
    # 2000 ticks (~200 s) of refusing to engage approximates the infinite-stalling limit (-2.00)
    never_engages = _simulate_fight(role=role, ticks=2000, engages=False)

    assert fast_clean > 1.0, f"{role} fast_clean={fast_clean:.3f}"
    assert fast_clean > slow_bloody, f"{role}: fast={fast_clean:.3f} <= slow={slow_bloody:.3f}"
    assert slow_bloody > never_engages, (
        f"{role}: slow={slow_bloody:.3f} <= stall={never_engages:.3f}"
    )
    assert never_engages < -1.5

    if role == "MeleeDps":
        fast_front = _simulate_fight(role="MeleeDps", ticks=150, rear_arc=False)
        assert fast_clean > fast_front


def test_dynamic_est_target_max_hp_switches_after_five_percent_drop() -> None:
    """Prior to 5% HP drop uses level prior; after >=5% drop switches to observed damage/delta."""
    engine = RewardEngine()
    base = make_solo_obs()
    mob = make_actor(spawn_id=400, revision=1, level=10, hp_pct=100, goal_authorized=True)
    obs0 = dataclasses.replace(base, target=mob, nearby=(mob,), events=())

    # Before 5% drop: level 10 prior = 15 * 10^1.5 ≈ 474.34
    prior = engine.estimate_target_max_hp(mob, self_level=10)
    assert prior == pytest.approx(15.0 * (10**1.5), rel=1e-5)

    # Deal 200 damage dropping mob from 100% -> 90% (10% drop >= 5%) -> true max HP = 2000!
    mob_90 = dataclasses.replace(mob, hp_pct=90)
    obs1 = dataclasses.replace(
        obs0,
        tick_ms=1100,
        target=mob_90,
        nearby=(mob_90,),
        events=(
            AgentEvent(
                kind="CombatHit",
                attacker_id=obs0.self_state.spawn_id,
                defender_id=400,
                damage=200,
                is_melee=True,
            ),
        ),
    )
    engine.step(obs0, obs1)
    assert engine.estimate_target_max_hp(mob_90, self_level=10) == pytest.approx(2000.0, rel=1e-5)


def test_goal_transition_evaluates_potential_on_old_goal_preventing_teleport_spike() -> None:
    """Across a goal switch, both `Phi` terms use the OLD goal (no spike, old progress kept)."""
    engine = RewardEngine(gamma=1.0)
    base = make_solo_obs()
    obs_prev = dataclasses.replace(
        base,
        self_state=dataclasses.replace(base.self_state, pos=(0.0, 0.0, 0.0), vel=(0.0, 0.0, 0.0)),
        goal=GoalDirective(kind="MoveTo", x=100.0, y=0.0, z=0.0, stop_radius=5.0),
        goal_has_live_target=False,
        events=(),
        action_outcomes=(),
    )
    # 1) Stationary switch to x=0.0 -> zero unearned potential spike
    obs_stationary = dataclasses.replace(
        obs_prev,
        tick_ms=1100,
        goal=GoalDirective(kind="MoveTo", x=0.0, y=0.0, z=0.0, stop_radius=5.0),
    )
    rb_static = engine.step(obs_prev, obs_stationary)
    assert rb_static.goal_shaping == pytest.approx(0.0, abs=1e-6)

    # 2) Player stepped +10 toward OLD goal (100,0,0) right as goal switched behind to (-50,0,0):
    #    OLD goal potential yields +0.20 (dist 100->90); NEW goal would wrongly yield -0.20,
    #    and mixed goals would yield an unearned +0.80 spike.
    obs_moved_switch = dataclasses.replace(
        obs_prev,
        tick_ms=1200,
        self_state=dataclasses.replace(base.self_state, pos=(10.0, 0.0, 0.0), vel=(10.0, 0.0, 0.0)),
        goal=GoalDirective(kind="MoveTo", x=-50.0, y=0.0, z=0.0, stop_radius=5.0),
    )
    rb_moved = engine.step(obs_prev, obs_moved_switch)
    assert rb_moved.goal_shaping == pytest.approx(0.20, abs=1e-6)


def test_rest_regen_cannot_farm_self_damage() -> None:
    """Losing HP (-0.8) and sitting to regen it (+0.6) is strictly net negative."""
    engine = RewardEngine()
    base = make_solo_obs()
    rest_goal = GoalDirective(kind="Rest", target_hp_pct=90)
    s_full = dataclasses.replace(
        base.self_state, hp_pct=90, hp_cur=900, hp_max=1000, posture="Sitting"
    )
    s_hurt = dataclasses.replace(s_full, hp_pct=40, hp_cur=400)
    obs0: AgentObservation = dataclasses.replace(
        base,
        goal=rest_goal,
        goal_has_live_target=False,
        self_state=s_full,
        events=(),
        action_outcomes=(),
    )
    obs1 = dataclasses.replace(
        obs0,
        tick_ms=1100,
        self_state=s_hurt,
        events=(
            AgentEvent(
                kind="CombatHit",
                attacker_id=201,
                defender_id=s_full.spawn_id,
                damage=500,
                is_melee=True,
            ),
        ),
    )
    obs2 = dataclasses.replace(obs0, tick_ms=1200, self_state=s_full, events=())
    r_dmg = engine.step(obs0, obs1)
    r_heal = engine.step(obs1, obs2)
    assert r_dmg.damage_taken == pytest.approx(-0.4, rel=1e-5)
    assert r_heal.rest_reward == pytest.approx(0.3, rel=1e-5)
    assert r_dmg.total + r_heal.total < 0.0
    assert math.isfinite(r_dmg.total + r_heal.total)


def test_group_est_target_max_hp_counts_all_attackers_and_updates_ema_once_per_tick() -> None:
    """Group hits update `est_target_max_hp` 1x/tick; self is paid only for its own hits."""
    engine = RewardEngine(hp_ema_alpha=0.25)
    base = make_solo_obs(tick_ms=1000)
    self_id = base.self_state.spawn_id
    ally_id = 301
    mob = dataclasses.replace(base.target, hp_pct=100, level=10, goal_authorized=True)  # type: ignore[arg-type]

    obs0 = dataclasses.replace(
        base,
        tick_ms=1000,
        target=mob,
        nearby=(mob,),
        events=(),
        action_outcomes=(),
    )
    # 1,000 HP target takes 250 from self and 750 from ally, dropping from 100% -> 0%
    mob_dead = dataclasses.replace(mob, hp_pct=0)
    obs1 = dataclasses.replace(
        obs0,
        tick_ms=1100,
        target=mob_dead,
        nearby=(mob_dead,),
        events=(
            AgentEvent(kind="CombatHit", attacker_id=self_id, defender_id=mob.spawn_id, damage=250),
            AgentEvent(kind="CombatHit", attacker_id=ally_id, defender_id=mob.spawn_id, damage=750),
        ),
    )
    r1 = engine.step(obs0, obs1)
    assert engine.estimate_target_max_hp(mob_dead, self_level=10) == pytest.approx(1000.0, rel=1e-5)
    assert r1.damage_dealt == pytest.approx(0.25, rel=1e-5)

    # Verify EMA updates strictly ONCE per tick even with multiple hits in a single tick
    engine2 = RewardEngine(hp_ema_alpha=0.25)
    mob2 = dataclasses.replace(mob, spawn_id=202, hp_pct=100)
    t0 = dataclasses.replace(obs0, target=mob2, nearby=(mob2,))
    # Tick 1: 100 dmg for 10% drop -> initializes ema_max_hp = 1000.0
    t1 = dataclasses.replace(
        t0,
        tick_ms=1100,
        target=dataclasses.replace(mob2, hp_pct=90),
        nearby=(dataclasses.replace(mob2, hp_pct=90),),
        events=(
            AgentEvent(
                kind="CombatHit", attacker_id=self_id, defender_id=mob2.spawn_id, damage=100
            ),
        ),
    )
    engine2.step(t0, t1)
    assert engine2.estimate_target_max_hp(mob2, self_level=10) == pytest.approx(1000.0, rel=1e-5)

    # Tick 2: 5 hits totalling 300 more dmg (cum_dmg=400) for 20% total drop -> raw est = 2000.0.
    # Exactly ONE EMA step: 0.75 * 1000.0 + 0.25 * 2000.0 = 1250.0.
    t2 = dataclasses.replace(
        t1,
        tick_ms=1200,
        target=dataclasses.replace(mob2, hp_pct=80),
        nearby=(dataclasses.replace(mob2, hp_pct=80),),
        events=tuple(
            AgentEvent(kind="CombatHit", attacker_id=self_id, defender_id=mob2.spawn_id, damage=60)
            for _ in range(5)
        ),
    )
    engine2.step(t1, t2)
    assert engine2.estimate_target_max_hp(mob2, self_level=10) == pytest.approx(1250.0, rel=1e-5)


def test_follow_member_losing_and_regaining_sight_gives_zero_goal_shaping() -> None:
    """Losing sight of the group leader (or regaining sight) never grants/penalizes shaping."""
    engine = RewardEngine(gamma=1.0)
    base = make_solo_obs(tick_ms=1000)
    leader_goal = GoalDirective(
        kind="FollowMember", member_spawn_id=501, member_revision=1, distance=15.0
    )
    leader_actor = dataclasses.replace(
        base.target,  # type: ignore[arg-type]
        spawn_id=501,
        revision=1,
        pos=(80.0, 0.0, 0.0),
    )
    self_origin = dataclasses.replace(base.self_state, pos=(0.0, 0.0, 0.0))

    obs_seen = dataclasses.replace(
        base,
        tick_ms=1000,
        self_state=self_origin,
        goal=leader_goal,
        goal_has_live_target=False,
        target=None,
        nearby=(leader_actor,),
        group=(),
        events=(),
        action_outcomes=(),
    )
    obs_lost = dataclasses.replace(obs_seen, tick_ms=1100, nearby=())
    obs_regained = dataclasses.replace(obs_seen, tick_ms=1200)

    r_lost = engine.step(obs_seen, obs_lost)
    r_regained = engine.step(obs_lost, obs_regained)
    assert r_lost.goal_shaping == pytest.approx(0.0, abs=1e-6)
    assert r_regained.goal_shaping == pytest.approx(0.0, abs=1e-6)


def test_death_cleanup_preserves_every_reward_through_kill_and_reuse() -> None:
    class Unpruned(RewardEngine):
        def _prune(self, obs: AgentObservation) -> None:
            pass

    old, new = Unpruned(), RewardEngine()
    base = dataclasses.replace(
        make_solo_obs(), target=None, nearby=(), events=(), action_outcomes=()
    )
    prev = base
    for i in range(256):
        # Reuse the first number, then exercise a stream of distinct victims.
        sid = 300 + max(0, i - 1)
        mob = make_actor(spawn_id=sid, revision=i + 1, hp_pct=100, goal_authorized=True)
        live = dataclasses.replace(base, target=mob, nearby=(mob,))
        hit = AgentEvent(
            kind="CombatHit", attacker_id=base.self_state.spawn_id, defender_id=sid, damage=10
        )
        hurt = dataclasses.replace(mob, hp_pct=50)
        middle = dataclasses.replace(live, target=hurt, nearby=(hurt,), events=(hit,))
        dead = dataclasses.replace(
            base, events=(hit, AgentEvent(kind="ActorDied", spawn_id=sid, was_target=True))
        )
        for curr in (live, middle, dead):
            result = new.step(prev, curr)
            assert result == old.step(prev, curr)
            prev = curr
        assert result.kill_bonus == 2
        assert not new._target_hp and not new._revisions
        assert not new._authorized_keys and not new._authorized_spawns


def test_reused_number_does_not_inherit_kill_authorization() -> None:
    engine = RewardEngine()
    base = make_solo_obs()
    first = make_actor(spawn_id=300, revision=1, goal_authorized=True)
    other = dataclasses.replace(first, revision=2, goal_authorized=False)
    prev = dataclasses.replace(base, target=first, nearby=(first,), events=())
    curr = dataclasses.replace(prev, target=other, nearby=(other,))
    engine.step(prev, curr)
    assert 300 not in engine._authorized_spawns


def test_death_with_victim_still_listed_does_not_recreate_tracker() -> None:
    engine = RewardEngine()
    mob = make_actor()
    live = dataclasses.replace(make_solo_obs(), target=mob, nearby=(mob,), events=())
    death = AgentEvent(kind="ActorDied", spawn_id=mob.spawn_id, was_target=True)
    dead = dataclasses.replace(live, events=(death,))
    empty = dataclasses.replace(live, target=None, nearby=())
    assert engine.step(live, dead).kill_bonus == 2
    engine.step(dead, empty)
    assert not engine._target_hp and not engine._revisions
    assert not engine._authorized_keys and not engine._authorized_spawns
