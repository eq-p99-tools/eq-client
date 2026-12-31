"""Progress-based shaped reward engine for Stage 3 online PPO (`docs/agent-training-spec.md` §5).

Key invariants:
- No positive per-tick combat bonuses; per-tick time cost (`-0.004`) applies whenever
  `obs.goal_has_live_target == true` (engaged or not), so stalling loses badly to fighting.
- Dynamic `est_target_max_hp` per `(spawn_id, revision)` switches from level prior
  `max(20, 15 * level^1.5)` to EMA(`cum_dmg / (delta_hp_pct / 100)`) once `delta_hp_pct >= 5`.
- Potential-based distance shaping `gamma * Phi(s_t) - Phi(s_{t-1})` evaluates BOTH terms on
  the OLD goal across goal switches (`goal_t != goal_{t-1}`) so goal changes never create
  unearned reward or penalty spikes.
- `SelfDied` (`-6.0`) is the ONLY true terminal state (`V_next = 0.0`).
"""

from __future__ import annotations

import math
from dataclasses import dataclass

from eq_agent_trainer.contract import ActorObs, AgentObservation, GoalDirective

GAMMA_DEFAULT: float = 0.998
REAR_ARC_RAD_THRESHOLD: float = 2.0
ERROR_FEEDBACKS: frozenset[str] = frozenset({"TooFarAway", "CannotSeeTarget", "NotStanding"})
ERROR_REJECTIONS: frozenset[str] = frozenset(
    {"OutOfMeleeRange", "NotStanding", "TargetPendingConfirmation"}
)


@dataclass(slots=True)
class _TargetHpTracker:
    initial_hp_pct: int | None = None
    cum_dmg: float = 0.0
    ema_max_hp: float | None = None


@dataclass(frozen=True, slots=True)
class RewardBreakdown:
    """Component breakdown of a single transition reward for diagnostics and unit tests."""

    damage_dealt: float = 0.0
    rear_arc_bonus: float = 0.0
    kill_bonus: float = 0.0
    damage_taken: float = 0.0
    self_died: float = 0.0
    time_cost: float = 0.0
    error_penalty: float = 0.0
    aggro_penalty: float = 0.0
    goal_shaping: float = 0.0
    goal_penalty: float = 0.0
    move_to_arrival: float = 0.0
    rest_reward: float = 0.0
    idle_move_penalty: float = 0.0
    smoothness_penalty: float = 0.0

    @property
    def total(self) -> float:
        return (
            self.damage_dealt
            + self.rear_arc_bonus
            + self.kill_bonus
            + self.damage_taken
            + self.self_died
            + self.time_cost
            + self.error_penalty
            + self.aggro_penalty
            + self.goal_shaping
            + self.goal_penalty
            + self.move_to_arrival
            + self.rest_reward
            + self.idle_move_penalty
            + self.smoothness_penalty
        )


def level_hp_prior(level: int | None, fallback_level: int = 1) -> float:
    """Level-based max-HP prior `max(20.0, 15.0 * level^1.5)` used before a 5% drop is seen."""
    lvl = max(1, int(fallback_level if level is None else level))
    return max(20.0, 15.0 * (lvl**1.5))


def _find_actor_by_spawn(obs: AgentObservation, spawn_id: int) -> ActorObs | None:
    if obs.target is not None and obs.target.spawn_id == spawn_id:
        return obs.target
    for actor in obs.nearby:
        if actor.spawn_id == spawn_id:
            return actor
    return None


def _all_actors(obs: AgentObservation) -> list[ActorObs]:
    seen: dict[tuple[int, int], ActorObs] = {}
    if obs.target is not None:
        seen[(obs.target.spawn_id, obs.target.revision)] = obs.target
    for a in obs.nearby:
        seen.setdefault((a.spawn_id, a.revision), a)
    return list(seen.values())


def _dist_to_goal(obs: AgentObservation, goal: GoalDirective) -> float | None:
    sx, sy, sz = obs.self_state.pos
    if goal.kind in ("HoldCamp", "MoveTo"):
        return math.sqrt((goal.x - sx) ** 2 + (goal.y - sy) ** 2 + (goal.z - sz) ** 2)
    if goal.kind == "FollowMember":
        for member in obs.group:
            if (
                member.spawn_id == goal.member_spawn_id
                and member.revision == goal.member_revision
                and member.pos is not None
            ):
                mx, my, mz = member.pos
                return math.sqrt((mx - sx) ** 2 + (my - sy) ** 2 + (mz - sz) ** 2)
        for actor in obs.nearby:
            if actor.spawn_id == goal.member_spawn_id and actor.revision == goal.member_revision:
                ax, ay, az = actor.pos
                return math.sqrt((ax - sx) ** 2 + (ay - sy) ** 2 + (az - sz) ** 2)
    return None


def goal_potential(obs: AgentObservation, goal: GoalDirective) -> float | None:
    """Potential `Phi(s) = -0.02 * clamp(dist_to_goal, 0, 100)`, or `None` when unknown."""
    if goal.kind not in ("MoveTo", "HoldCamp", "FollowMember"):
        return None
    dist = _dist_to_goal(obs, goal)
    if dist is None or not math.isfinite(dist):
        return None
    return -0.02 * max(0.0, min(100.0, dist))


class RewardEngine:
    """Stateful per-agent reward calculator matching `docs/agent-training-spec.md` Section 5."""

    def __init__(self, *, gamma: float = GAMMA_DEFAULT, hp_ema_alpha: float = 0.25) -> None:
        self.gamma = float(gamma)
        self.hp_ema_alpha = float(hp_ema_alpha)
        self._target_hp: dict[tuple[int, int], _TargetHpTracker] = {}
        self._authorized_keys: set[tuple[int, int]] = set()
        self._authorized_spawns: set[int] = set()
        self._revisions: dict[int, int] = {}
        self._move_to_arrived_goal: GoalDirective | None = None
        self._prev_steer: tuple[float, float, float] | None = None

    def reset(self) -> None:
        """Reset per-episode tracking (target HP estimates, arrival flags, steer history)."""
        self._target_hp.clear()
        self._authorized_keys.clear()
        self._authorized_spawns.clear()
        self._revisions.clear()
        self._move_to_arrived_goal = None
        self._prev_steer = None

    def estimate_target_max_hp(self, actor: ActorObs, self_level: int) -> float:
        """Return current dynamic `est_target_max_hp` for `actor`."""
        key = (actor.spawn_id, actor.revision)
        tr = self._target_hp.get(key)
        if tr is not None and tr.ema_max_hp is not None:
            return tr.ema_max_hp
        return level_hp_prior(actor.level, fallback_level=self_level)

    def _register_actors(self, obs: AgentObservation, *, previous: bool = False) -> None:
        """Record newly observed actors' initial HP% and authorization without updating EMA."""
        for actor in _all_actors(obs):
            # A victim can still be listed in the observation announcing
            # its death. Do not recreate a tracker retired on the last tick.
            if (
                previous
                and actor.spawn_id not in self._revisions
                and any(e.kind == "ActorDied" and e.spawn_id == actor.spawn_id for e in obs.events)
            ):
                continue
            self._revisions.setdefault(actor.spawn_id, actor.revision)
            key = (actor.spawn_id, actor.revision)
            if actor.goal_authorized:
                self._authorized_keys.add(key)
                self._authorized_spawns.add(actor.spawn_id)
            tr = self._target_hp.get(key)
            if tr is None:
                self._target_hp[key] = _TargetHpTracker(initial_hp_pct=actor.hp_pct)
            elif tr.initial_hp_pct is None and actor.hp_pct is not None:
                tr.initial_hp_pct = actor.hp_pct

    def _update_hp_estimates(self, prev_obs: AgentObservation, curr_obs: AgentObservation) -> None:
        """Update per-target `ema_max_hp` at most once per tick using cumulative seen damage."""
        self._register_actors(curr_obs)
        updated: set[tuple[int, int]] = set()

        def _apply_once(key: tuple[int, int], hp_pct: int | None) -> None:
            if key in updated or hp_pct is None:
                return
            tr = self._target_hp.get(key)
            if tr is None or tr.initial_hp_pct is None or tr.cum_dmg <= 0.0:
                return
            delta_pct = tr.initial_hp_pct - hp_pct
            if delta_pct < 5:
                return
            est = max(20.0, tr.cum_dmg / (delta_pct / 100.0))
            if tr.ema_max_hp is None:
                tr.ema_max_hp = est
            else:
                tr.ema_max_hp = (1.0 - self.hp_ema_alpha) * tr.ema_max_hp + self.hp_ema_alpha * est
            updated.add(key)

        for actor in _all_actors(curr_obs):
            _apply_once((actor.spawn_id, actor.revision), actor.hp_pct)

        # If a target died and despawned on the same tick, treat its final HP% as 0 once.
        for ev in curr_obs.events:
            if ev.kind == "ActorDied" and ev.spawn_id is not None:
                prev_actor = _find_actor_by_spawn(prev_obs, ev.spawn_id)
                if prev_actor is not None:
                    _apply_once((prev_actor.spawn_id, prev_actor.revision), 0)

    def step(
        self,
        prev_obs: AgentObservation,
        curr_obs: AgentObservation,
        *,
        steer: tuple[float, float, float] = (0.0, 0.0, 0.0),
        is_moving_intent: bool = False,
    ) -> RewardBreakdown:
        """Compute shaped reward for transition `(prev_obs -> curr_obs)`."""
        self._register_actors(prev_obs, previous=True)

        self_id = curr_obs.self_state.spawn_id
        self_level = curr_obs.self_state.level
        self_max_hp = (
            float(curr_obs.self_state.hp_max)
            if curr_obs.self_state.hp_max is not None and curr_obs.self_state.hp_max > 0
            else level_hp_prior(self_level, fallback_level=self_level)
        )
        role = curr_obs.goal.role

        # Pass 1: accumulate cumulative damage seen on every target from ALL attackers (including
        # groupmates), then update each target's dynamic `est_target_max_hp` EMA once for this tick.
        for ev in curr_obs.events:
            if ev.kind == "CombatHit" and ev.damage > 0 and ev.defender_id is not None:
                actor = _find_actor_by_spawn(curr_obs, ev.defender_id) or _find_actor_by_spawn(
                    prev_obs, ev.defender_id
                )
                if actor is not None:
                    key = (actor.spawn_id, actor.revision)
                    tr = self._target_hp.setdefault(
                        key, _TargetHpTracker(initial_hp_pct=actor.hp_pct)
                    )
                    tr.cum_dmg += float(ev.damage)

        self._update_hp_estimates(prev_obs, curr_obs)

        # Pass 2: compute rewards strictly from the character's own hits and events.
        dmg_dealt_r = 0.0
        rear_arc_r = 0.0
        kill_r = 0.0
        dmg_taken_r = 0.0
        self_died_r = 0.0
        err_r = 0.0

        for ev in curr_obs.events:
            if ev.kind == "CombatHit" and ev.damage > 0:
                if ev.attacker_id == self_id and ev.defender_id is not None:
                    actor = _find_actor_by_spawn(curr_obs, ev.defender_id) or _find_actor_by_spawn(
                        prev_obs, ev.defender_id
                    )
                    if actor is not None:
                        key = (actor.spawn_id, actor.revision)
                        authorized = actor.goal_authorized or (key in self._authorized_keys)
                        if authorized:
                            est_max = self.estimate_target_max_hp(actor, self_level)
                            frac = float(ev.damage) / est_max
                            dmg_dealt_r += 1.0 * frac
                            if (
                                role == "MeleeDps"
                                and abs(actor.target_facing_rel) > REAR_ARC_RAD_THRESHOLD
                            ):
                                rear_arc_r += 0.25 * frac

                if ev.defender_id == self_id:
                    dmg_taken_r -= 0.8 * (float(ev.damage) / self_max_hp)

            elif ev.kind == "ActorDied" and ev.was_target and ev.spawn_id is not None:
                prev_actor = _find_actor_by_spawn(prev_obs, ev.spawn_id)
                is_auth = (prev_actor is not None and prev_actor.goal_authorized) or (
                    ev.spawn_id in self._authorized_spawns
                )
                if is_auth:
                    kill_r += 2.0

            elif ev.kind == "SelfDied":
                self_died_r -= 6.0

            elif ev.kind == "ActionFeedback" and ev.feedback in ERROR_FEEDBACKS:
                err_r -= 0.04

        for outcome in curr_obs.action_outcomes:
            if outcome.stage.kind == "Rejected" and outcome.stage.reason in ERROR_REJECTIONS:
                err_r -= 0.04

        # Per-tick target time cost whenever goal_has_live_target == True (engaged or not!)
        time_cost_r = -0.004 if curr_obs.goal_has_live_target else 0.0

        # Role-specific aggro penalties (latest-victim tracking)
        aggro_r = 0.0
        actors_curr = _all_actors(curr_obs)
        if role == "MainTank":
            if any(a.hitting_group_member is not None and a.posture != "Dead" for a in actors_curr):
                aggro_r -= 0.02
        elif role == "MeleeDps":
            tank_in_zone_alive = any(
                m.spawn_id is not None and (m.hp_pct is None or m.hp_pct > 0)
                for m in curr_obs.group
            )
            if tank_in_zone_alive and any(a.is_hitting_me for a in actors_curr):
                aggro_r -= 0.02

        # Potential-based goal shaping: ALWAYS evaluate both Phi(s_t) and Phi(s_{t-1}) on the
        # OLD goal whenever goal switches so switching goals never causes unearned reward spikes.
        # Give zero shaping across ZoneChanged or whenever either distance is unknown.
        zone_changed = any(ev.kind == "ZoneChanged" for ev in curr_obs.events)
        if zone_changed:
            goal_shaping_r = 0.0
        else:
            eval_goal = prev_obs.goal if curr_obs.goal != prev_obs.goal else curr_obs.goal
            phi_prev = goal_potential(prev_obs, eval_goal)
            phi_curr = goal_potential(curr_obs, eval_goal)
            if phi_prev is None or phi_curr is None:
                goal_shaping_r = 0.0
            else:
                goal_shaping_r = self.gamma * phi_curr - phi_prev

        # Camp radius / FollowMember leash penalties & one-time MoveTo arrival bonus
        goal_penalty_r = 0.0
        move_to_arrival_r = 0.0
        goal = curr_obs.goal
        if goal.kind == "HoldCamp":
            dist = _dist_to_goal(curr_obs, goal)
            chasing_engaged = any(
                a.goal_authorized and a.hp_pct is not None and a.hp_pct < 100 for a in actors_curr
            )
            if dist is not None and dist > goal.radius and not chasing_engaged:
                goal_penalty_r -= 0.01
        elif goal.kind == "FollowMember":
            dist = _dist_to_goal(curr_obs, goal)
            if dist is not None and dist > goal.distance + 10.0:
                goal_penalty_r -= 0.01
        elif goal.kind == "MoveTo":
            dist = _dist_to_goal(curr_obs, goal)
            if dist is not None and dist <= goal.stop_radius and self._move_to_arrived_goal != goal:
                move_to_arrival_r += 0.5
                self._move_to_arrived_goal = goal

        # Rest goal progress-based HP recovery
        rest_r = 0.0
        if goal.kind == "Rest":
            if (
                curr_obs.self_state.posture == "Sitting"
                and prev_obs.self_state.hp_pct < goal.target_hp_pct
            ):
                hp_gain = max(
                    0,
                    min(curr_obs.self_state.hp_pct, goal.target_hp_pct)
                    - prev_obs.self_state.hp_pct,
                )
                rest_r += 0.6 * (hp_gain / 100.0)
            if curr_obs.self_state.hp_pct < goal.target_hp_pct:
                rest_r -= 0.002

        # Idle goal unnecessary-movement penalty
        idle_move_r = 0.0
        if goal.kind == "Idle":
            vx, vy, vz = curr_obs.self_state.vel
            speed = math.sqrt(vx * vx + vy * vy + vz * vz)
            if is_moving_intent or speed > 0.5:
                idle_move_r -= 0.005

        # Smoothness regularization: -0.005 * ||steer_t - steer_{t-1}||^2
        smooth_r = 0.0
        if self._prev_steer is not None:
            ds = (
                (steer[0] - self._prev_steer[0]) ** 2
                + (steer[1] - self._prev_steer[1]) ** 2
                + (steer[2] - self._prev_steer[2]) ** 2
            )
            smooth_r -= 0.005 * ds
        self._prev_steer = steer

        self._prune(curr_obs)

        return RewardBreakdown(
            damage_dealt=dmg_dealt_r,
            rear_arc_bonus=rear_arc_r,
            kill_bonus=kill_r,
            damage_taken=dmg_taken_r,
            self_died=self_died_r,
            time_cost=time_cost_r,
            error_penalty=err_r,
            aggro_penalty=aggro_r,
            goal_shaping=goal_shaping_r,
            goal_penalty=goal_penalty_r,
            move_to_arrival=move_to_arrival_r,
            rest_reward=rest_r,
            idle_move_penalty=idle_move_r,
            smoothness_penalty=smooth_r,
        )

    def _prune(self, obs: AgentObservation) -> None:
        """Only retire an incarnation after scoring its last damage and kill."""
        dead = {e.spawn_id for e in obs.events if e.kind == "ActorDied"}
        for actor in _all_actors(obs):
            sid = actor.spawn_id
            old = self._revisions.get(sid)
            if old is not None and old != actor.revision:
                self._target_hp.pop((sid, old), None)
                self._authorized_keys.discard((sid, old))
                if (sid, actor.revision) not in self._authorized_keys:
                    self._authorized_spawns.discard(sid)
                # A replacement may already be visible in the death tick.
                dead.discard(sid)
            self._revisions[sid] = actor.revision
        for sid in dead:
            if sid is not None:
                revision = self._revisions.pop(sid, None)
                if revision is not None:
                    self._target_hp.pop((sid, revision), None)
                    self._authorized_keys.discard((sid, revision))
                self._authorized_spawns.discard(sid)
