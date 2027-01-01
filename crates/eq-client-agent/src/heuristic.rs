//! Deterministic baseline using the same observation and intent as a learned policy.
//! The host supplies disposition, eligibility, melee range and skill readiness.
//! All commands still pass through the normal action arbiter.

use crate::{
    Ability, ActionHead, ActionOutcomeStage as Stage, ActorKind, ActorObs, AgentIntent,
    AgentObservation as Obs, AgentStepInput, AssistSelection, CombatRole as Role, ConfirmationKind,
    GoalDirective as Goal, LocomotionIntent as Motion, MELEE_ABILITIES, PostureChoice as Pose,
    PostureKind, SelfObs, TargetAction as Target,
};

use crate::arbitrate::{follow_position, living, member};
use eq_client_core::{WorldPosition, render_vector};
use eq_client_movement::{driver, pursuit};

mod focus;
use focus::TankFocus;

type Key = (u16, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    agent: u32,
    session: u64,
    admission: u64,
    episode: u64,
    epoch: u64,
}

#[derive(Debug, Default)]
enum Selection {
    #[default]
    Ready,
    Waiting {
        tick: u64,
        action: Target,
    },
    ClearOnce,
    Suspended,
}

/// One policy per controlled character. Feed observations in decision order.
/// The policy has no wall clock, connection or access to unobserved world state.
#[derive(Debug, Default)]
pub struct HeuristicMeleePolicy {
    pub(crate) mana_rest: bool,
    pub(crate) top_up: bool,
    pub(crate) healer: Option<bool>,
    scope: Option<Scope>,
    latest: Option<u64>,
    selection: Selection,
    // Member and observation time of the last settled assist.
    assisted: Option<(Key, u64)>,
    last_opponent: Option<Key>,
    confirmed: Option<AssistSelection>,
    focus: TankFocus,
    // Rooted in this client's sight, and no swing since.
    pub(crate) roots: std::collections::BTreeSet<Key>,
    rear: crate::steering::RearGuard,
    consider: AutoConsider,
}

fn key(actor: &ActorObs) -> Key {
    (actor.spawn_id, actor.revision)
}

fn actors(obs: &Obs) -> impl Iterator<Item = &ActorObs> {
    obs.target.iter().chain(obs.nearby.iter().filter(|actor| {
        obs.target
            .as_ref()
            .is_none_or(|current| current.spawn_id != actor.spawn_id)
    }))
}

fn threatened_by(actor: &ActorObs) -> bool {
    actor.combat.is_hitting_me || actor.combat.hitting_group_member.is_some()
}

// A new observed fight is a reason for a fresh assist decision, even
// when the member had no target on our last query. Never choose or
// authorize an attack directly from a damage event.
fn member_opponent(obs: &Obs, who: Key) -> Option<Key> {
    obs.events.iter().rev().find_map(|event| {
        let crate::AgentEvent::CombatHit {
            attacker_id: Some(attacker),
            defender_id: Some(defender),
            is_melee: true,
            ..
        } = event
        else {
            return None;
        };
        if *attacker != who.0 {
            return None;
        }
        actors(obs)
            .find(|a| a.spawn_id == *defender && a.kind == ActorKind::Npc && living(a))
            .map(key)
    })
}

fn eligible(obs: &Obs, actor: &ActorObs) -> bool {
    actor.attackable
        && actor.combat.goal_authorized
        && actor.kind == ActorKind::Npc
        && living(actor)
        && match obs.goal {
            Goal::EngageTarget {
                spawn_id, revision, ..
            } => key(actor) == (spawn_id, revision),
            Goal::HoldCamp { .. } | Goal::AssistMember { .. } => true,
            _ => threatened_by(actor),
        }
}

fn current_role(obs: &Obs) -> Option<Role> {
    match obs.goal {
        Goal::AssistMember {
            member_spawn_id,
            member_revision,
            role,
        } => member(obs, (member_spawn_id, member_revision)).then_some(role),
        Goal::FollowMember {
            member_spawn_id,
            member_revision,
            ..
        } => member(obs, (member_spawn_id, member_revision)).then_some(Role::Solo),
        Goal::HoldCamp { role, .. } | Goal::EngageTarget { role, .. } => Some(role),
        _ => Some(Role::Solo),
    }
}

/// Version recorded alongside trajectories. The observation layout is unchanged.
pub(crate) const TARGET_TIE_RULE_VERSION: u8 = 3;
const HEALTH_BAND: u8 = 5;

fn tank_choice(obs: &Obs) -> Option<Key> {
    let Goal::AssistMember {
        member_spawn_id,
        member_revision,
        role: Role::MeleeDps,
    } = obs.goal
    else {
        return None;
    };
    let tank = (member_spawn_id, member_revision);
    if !member(obs, tank) {
        return None;
    }
    let swing = member_opponent(obs, tank).map(|opponent| (member_spawn_id, opponent));
    let attackers = actors(obs)
        .filter(|a| a.kind == ActorKind::Npc && living(a))
        .filter_map(|a| Some((key(a), a.combat.hitting_group_member?)));
    crate::tank_opponent(member_spawn_id, swing.into_iter(), attackers)
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Rank {
    Runner,
    Committed,
    ProtectGroup,
    Fight,
    Fresh,
}

/// Rank first. Only a tank fighting alone can leave a permitted current
/// target of the best rank to rejoin a helper on a weaker opponent.
/// For a new target, narrow the best rank in steps so ties cannot chain:
/// 1. the tank's creature
/// 2. creatures in melee reach before those out of reach, by the existing
///    `in_melee_range`. If none is in reach, everyone stays in
/// 3. lowest health, everyone within 5 points of it stays in. If nobody's
///    health is known, everyone stays in
/// 4. nearest, everyone within 2 units of it stays in
/// 5. lowest spawn ID
///
/// For grading and loss, all remaining candidates before step 5 are equal.
fn opponent<'a>(
    obs: &'a Obs,
    role: Role,
    confirmed: Option<AssistSelection>,
    policy: &HeuristicMeleePolicy,
) -> Option<&'a ActorObs> {
    let focus = &policy.focus;
    let selected = obs.target.as_ref().map(key);
    let solo_fight = role == Role::Solo
        && matches!(obs.goal, Goal::HoldCamp { .. })
        && obs.self_state.auto_attack_on;
    let rank = |actor: &ActorObs| {
        let runner = policy.runner(obs, actor);
        let priority = if role != Role::MainTank && runner {
            Rank::Runner
        } else if confirmed.is_some_and(|a| a.target == key(actor))
            || (solo_fight && selected == Some(key(actor)) && actor.combat.in_melee_range)
        {
            // Honor a confirmed assist and the solo melee commitment.
            // A selected target alone has neither privilege.
            Rank::Committed
        } else if role == Role::MainTank && actor.combat.hitting_group_member.is_some() {
            Rank::ProtectGroup
        } else if role == Role::MeleeDps || threatened_by(actor) {
            Rank::Fight
        } else {
            Rank::Fresh
        };
        (priority, role == Role::MainTank && !runner)
    };
    let park = policy.can_park(obs);
    let available = |a: &ActorObs| eligible(obs, a) && (!park || !policy.parked(obs, a));
    let candidates = || actors(obs).filter(|a| available(a));
    let best = candidates().map(rank).min()?;
    let peers = || candidates().filter(|a| rank(a) == best);
    if let Some(current) = obs
        .target
        .as_ref()
        .filter(|a| available(a) && rank(a) == best)
    {
        if role == Role::MainTank
            && let Some(hp) = current.hp_pct
            && focus.can_rejoin(obs, key(current))
        {
            let helpers = peers()
                .filter(|a| focus.helped(key(a)))
                .filter(|a| a.hp_pct.is_some_and(|h| h.saturating_add(HEALTH_BAND) < hp))
                .collect();
            return by_health_and_distance(helpers).or(Some(current));
        }
        return Some(current);
    }
    let mut choices: Vec<_> = peers().collect();
    if let Some(tank) = tank_choice(obs)
        && let Some(&actor) = choices.iter().find(|a| key(a) == tank)
    {
        return Some(actor);
    }
    if choices.iter().any(|a| a.combat.in_melee_range) {
        choices.retain(|a| a.combat.in_melee_range);
    }
    by_health_and_distance(choices)
}

fn by_health_and_distance(mut choices: Vec<&ActorObs>) -> Option<&ActorObs> {
    if let Some(lowest) = choices.iter().filter_map(|a| a.hp_pct).min() {
        let limit = lowest.saturating_add(HEALTH_BAND);
        choices.retain(|a| a.hp_pct.is_some_and(|hp| hp <= limit));
    }
    let nearest = choices.iter().map(|a| a.distance).min_by(f32::total_cmp)?;
    choices
        .into_iter()
        .filter(|a| a.distance <= nearest + 2.)
        .min_by_key(|a| key(a))
}

fn skill(me: &SelfObs, actor: &ActorObs, role: Role) -> Option<Ability> {
    let ready = |ability| {
        me.abilities.iter().any(|state| {
            state.ability == ability && state.has_skill && state.ready && state.remaining_ms == 0
        })
    };
    if role == Role::MainTank
        && actor.combat.hitting_group_member.is_some()
        && actor.combat.in_melee_range
        && ready(Ability::Taunt)
    {
        return Some(Ability::Taunt);
    }
    if me.hp_pct < 50 && ready(Ability::Mend) {
        return Some(Ability::Mend);
    }
    if !actor.combat.in_melee_range || actor.rel_bearing.abs() > std::f32::consts::FRAC_PI_2 {
        return None;
    }
    let behind = actor.target_facing_rel.abs() > std::f32::consts::FRAC_PI_2;
    if behind && ready(Ability::Backstab) {
        return Some(Ability::Backstab);
    }
    if me.class_id == 7 {
        // Monk training levels from the wiki's class table. Dragon Punch
        // and the Iksar's Tail Rake use the same skill. The observation's
        // fixed ability order is independent of this preference.
        return [
            (30, Ability::FlyingKick),
            (25, Ability::DragonPunch),
            (20, Ability::EagleStrike),
            (10, Ability::TigerClaw),
            (5, Ability::RoundKick),
            (1, Ability::Kick),
        ]
        .into_iter()
        .find_map(|(level, ability)| (me.level >= level && ready(ability)).then_some(ability));
    }
    MELEE_ABILITIES.into_iter().find(|&ability| {
        !matches!(
            ability,
            Ability::Taunt | Ability::Mend | Ability::BindWound | Ability::Backstab
        ) && ready(ability)
    })
}

fn stick((spawn_id, revision): Key, distance: f32, behind: bool) -> Motion {
    if !distance.is_finite() || distance <= 0. {
        return Motion::Idle;
    }
    Motion::StickTarget {
        spawn_id,
        revision,
        desired_range: distance,
        behind,
    }
}

fn separation([from_x, from_y, from_z]: [f32; 3], [x, y, z]: [f32; 3]) -> f32 {
    (from_x - x).hypot(from_y - y).hypot(from_z - z)
}

fn travel(obs: &Obs) -> Motion {
    match obs.goal {
        Goal::HoldCamp {
            x,
            y,
            z,
            radius: stop_radius,
            ..
        }
        | Goal::MoveTo {
            x,
            y,
            z,
            stop_radius,
        } => {
            // The observation has a standing origin, but no floor or body offset.
            let (_, distance) = pursuit::guide(
                render_vector(obs.self_state.pos).into(),
                WorldPosition {
                    x,
                    y,
                    z,
                    heading: 0.,
                },
            );
            if obs.nav_hint.navmesh_ready
                && distance.is_finite()
                && stop_radius > 0.
                && !driver::point_arrived(
                    distance,
                    obs.self_state.pos[2] - z,
                    stop_radius,
                    driver::point_height_allowance(),
                )
            {
                return Motion::NavigateTo {
                    x,
                    y,
                    z,
                    stop_radius,
                };
            }
        }
        Goal::FollowMember {
            member_spawn_id,
            member_revision,
            distance,
        } => {
            let who = (member_spawn_id, member_revision);
            if follow_position(obs, who)
                .map(|pos| separation(obs.self_state.pos, pos))
                .is_some_and(|gap| gap.is_finite() && gap > distance)
            {
                return stick(who, distance, false);
            }
        }
        _ => {}
    }
    Motion::Idle
}

// Actor identity can occur in both the target slot and the bounded list.
fn unknown(obs: &Obs, who: Key, assisted: Option<AssistSelection>) -> bool {
    let selected = obs.target.as_ref().filter(|a| a.spawn_id == who.0);
    let mut nearby = obs.nearby.iter().filter(|a| a.spawn_id == who.0);
    let first = nearby.next();
    let Some(actor) = selected.or(first) else {
        return false;
    };
    let valid = |a: &ActorObs| {
        key(a) == who
            && a.kind == ActorKind::Npc
            && living(a)
            && !a.con_known
            && !a.is_group_member
            && a.pos.into_iter().all(f32::is_finite)
    };
    if who.0 == 0
        || who.1 == 0
        || who.0 == obs.self_state.spawn_id
        || nearby.next().is_some()
        || !valid(actor)
        || first.is_some_and(|a| !valid(a))
        || obs.group.iter().any(|m| m.spawn_id == Some(who.0))
    {
        return false;
    }
    match obs.goal {
        Goal::EngageTarget {
            spawn_id, revision, ..
        } => who == (spawn_id, revision),
        Goal::HoldCamp {
            x,
            y,
            z,
            radius,
            ref filter,
            ..
        } => {
            radius.is_finite()
                && radius > 0.
                && [x, y, z].into_iter().all(f32::is_finite)
                && (threatened_by(actor)
                    || separation(actor.pos, [x, y, z]) <= radius
                        && filter.permits_name(&actor.name))
        }
        Goal::AssistMember {
            member_spawn_id,
            member_revision,
            ..
        } => {
            selected.is_some()
                && assisted.is_some_and(|a| {
                    a.target == who
                        && a.member == (member_spawn_id, member_revision)
                        && member(obs, a.member)
                })
        }
        _ => false,
    }
}

/// Round-robin queries, at most one per second per admission. The actor
/// projection lacks merchant and pet evidence. The host must still check
/// those facts and any outstanding consideration before submission.
#[derive(Debug, Default)]
pub(crate) struct AutoConsider {
    last: Option<(u64, u64, Key)>,
}

impl AutoConsider {
    /// Fill a free target head only on a fresh accepted decision. The
    /// assisted binding must come from a confirmed assist receipt.
    pub(crate) fn augment(
        &mut self,
        source: &Obs,
        live: &Obs,
        assisted: Option<AssistSelection>,
        intent: &mut AgentIntent,
    ) {
        if intent.combat.target.is_some()
            || intent.combat.posture == Some(Pose::Sit)
            || source.admission_id != live.admission_id
            || source.zone != live.zone
            || source.self_state.spawn_id != live.self_state.spawn_id
            || source.tick_ms > live.tick_ms
            || source.goal != live.goal
            || [source, live].iter().any(|o| {
                let me = &o.self_state;
                me.posture != PostureKind::Standing || me.status.stunned || me.status.unconscious
            })
        {
            return;
        }
        let previous = self
            .last
            .filter(|(admission, _, _)| *admission == live.admission_id);
        if previous.is_some_and(|(_, at, _)| live.tick_ms.saturating_sub(at) < 1_000) {
            return;
        }
        let next = actors(source)
            .map(key)
            .filter(|&who| unknown(source, who, assisted) && unknown(live, who, assisted))
            .min_by_key(|&who| (previous.is_some_and(|(_, _, last)| who <= last), who));
        if let Some((spawn_id, revision)) = next {
            self.last = Some((live.admission_id, live.tick_ms, (spawn_id, revision)));
            intent.combat.target = Some(Target::Consider { spawn_id, revision });
        }
    }
}

impl HeuristicMeleePolicy {
    /// Decide once for this beat. The returned intent never assumes a request
    /// changed the selected actor, posture or recovery timer.
    #[must_use]
    pub fn decide(&mut self, step: &AgentStepInput) -> AgentIntent {
        let obs = &step.obs;
        let scope = Scope {
            agent: step.agent_id,
            session: step.session_id,
            admission: obs.admission_id,
            episode: step.episode_id,
            epoch: step.control_epoch,
        };
        if self.scope == Some(scope) && self.latest.is_some_and(|last| step.tick_id <= last) {
            return AgentIntent::default();
        }
        if self.scope != Some(scope) || step.episode_reset || step.recurrent_reset {
            *self = Self {
                scope: Some(scope),
                mana_rest: self.mana_rest,
                top_up: self.top_up,
                healer: self.healer,
                roots: std::mem::take(&mut self.roots),
                ..Self::default()
            };
        }
        self.latest = Some(step.tick_id);
        self.rear.observe(obs);
        self.focus.observe(obs);
        self.settle(obs);
        if self.confirmed.is_some_and(|a| {
            obs.target.as_ref().is_none_or(|actor| {
                // An unknown con still needs the receipt to request /consider.
                key(actor) != a.target
                    || !living(actor)
                    || actor.kind != ActorKind::Npc
                    || (actor.con_known && !eligible(obs, actor))
            }) || !member(obs, a.member)
                || !matches!(obs.goal,Goal::AssistMember{member_spawn_id,member_revision,..}
                if a.member == (member_spawn_id,member_revision))
        }) {
            self.confirmed = None;
        }
        if self.can_meditate(obs) {
            let mut idle = AgentIntent::default();
            if obs.self_state.posture == PostureKind::Standing {
                idle.combat.posture = Some(Pose::Sit);
            }
            return idle;
        }
        if let Some(casting) = self.healer {
            return Self::support(obs, casting);
        }
        let mut intent = self.plan(obs);
        if matches!(self.selection, Selection::Ready) {
            self.consider.augment(obs, obs, self.confirmed, &mut intent);
        }
        if let Some(action) = intent.combat.target
            && !matches!(action, Target::Consider { .. })
        {
            self.confirmed = None;
            self.selection = Selection::Waiting {
                tick: step.tick_id,
                action,
            };
        }
        intent
    }

    fn can_meditate(&self, obs: &Obs) -> bool {
        let me = &obs.self_state;
        self.top_up
            && matches!(obs.goal, Goal::HoldCamp { .. })
            && matches!(self.selection, Selection::Ready)
            && self.healer != Some(true)
            && !me.status.stunned
            && !me.status.unconscious
            && !me.auto_attack_on
            && matches!(me.posture, PostureKind::Standing | PostureKind::Sitting)
            && !obs.goal_has_live_target
            && !actors(obs).any(threatened_by)
            && matches!(travel(obs), Motion::Idle)
    }

    fn settle(&mut self, obs: &Obs) {
        let Selection::Waiting { tick, action } = self.selection else {
            return;
        };
        for out in &obs.action_outcomes {
            if out.head != ActionHead::Target || out.origin_tick_id != tick {
                continue;
            }
            let resolved = match out.stage {
                Stage::Confirmed(ConfirmationKind::TargetChanged) => match action {
                    Target::Select { spawn_id, revision } => {
                        obs.target.as_ref().map(key) == Some((spawn_id, revision))
                    }
                    Target::Clear => obs.target.is_none(),
                    Target::Assist {
                        member_spawn_id,
                        member_revision,
                    } => {
                        self.confirmed = obs.target.as_ref().map(|actor| AssistSelection {
                            member: (member_spawn_id, member_revision),
                            target: key(actor),
                        });
                        self.confirmed.is_some()
                    }
                    Target::Consider { .. } => false,
                },
                Stage::TimedOut => false,
                Stage::Rejected(_) | Stage::Failed(_) => !matches!(action, Target::Clear),
                Stage::Sent { .. } | Stage::Confirmed(_) => continue,
            };
            if let Target::Assist {
                member_spawn_id,
                member_revision,
            } = action
            {
                self.assisted = Some(((member_spawn_id, member_revision), obs.tick_ms));
            }
            // A timeout can leave the old target in place. Reconcile once;
            // failed reconciliation requires a fresh control scope.
            self.selection = if resolved {
                Selection::Ready
            } else if matches!(action, Target::Clear) {
                Selection::Suspended
            } else {
                Selection::ClearOnce
            };
            break;
        }
    }

    fn runner(&self, obs: &Obs, actor: &ActorObs) -> bool {
        (self.roots.contains(&key(actor)) && crate::goal::weak(actor))
            || crate::goal::fleeing(actor, obs.self_state.pos)
    }

    fn parked(&self, obs: &Obs, actor: &ActorObs) -> bool {
        self.roots.contains(&key(actor)) && !self.runner(obs, actor)
    }

    // Do not leave the last opponent alone, or let two quiet roots
    // exclude each other. An idle bystander is no reason to wait.
    fn can_park(&self, obs: &Obs) -> bool {
        !self.roots.is_empty()
            && actors(obs).any(|a| eligible(obs, a) && self.parked(obs, a))
            && actors(obs).any(|a| {
                eligible(obs, a)
                    && !self.parked(obs, a)
                    && (threatened_by(a) || self.runner(obs, a))
            })
    }

    fn remember_opponent(&mut self, obs: &Obs, actor: &ActorObs) {
        if matches!(obs.goal, Goal::AssistMember { .. }) {
            // After a direct switch the old assist receipt is no longer useful.
            if self.runner(obs, actor) {
                self.assisted = None;
            }
            self.last_opponent = Some(key(actor));
        }
    }

    // The nearest of several attackers can differ for each helper. Ask once
    // whom the member fights, and choose alone only if that didn't help.
    fn pick(&self, obs: &Obs, actor: &ActorObs) -> Target {
        match obs.goal {
            Goal::AssistMember {
                member_spawn_id,
                member_revision,
                role: Role::MeleeDps,
            } if !self.runner(obs, actor)
                && !self.can_park(obs)
                && self.may_ask(obs, (member_spawn_id, member_revision))
                && actors(obs).filter(|a| eligible(obs, a)).nth(1).is_some() =>
            {
                Target::Assist {
                    member_spawn_id,
                    member_revision,
                }
            }
            _ => Target::Select {
                spawn_id: actor.spawn_id,
                revision: actor.revision,
            },
        }
    }

    fn may_ask(&self, obs: &Obs, who: Key) -> bool {
        self.assisted.is_none_or(|(member, settled)| {
            member != who || obs.tick_ms.saturating_sub(settled) >= 3_000
        })
    }

    fn support(obs: &Obs, casting: bool) -> AgentIntent {
        let me = &obs.self_state;
        let mut idle = AgentIntent::default();
        idle.combat.auto_attack = me.auto_attack_on.then_some(false);
        if me.status.stunned || me.status.unconscious || me.posture == PostureKind::Dead {
            return idle;
        }
        let rest = !casting
            && matches!(obs.goal, Goal::Rest { .. })
            && !actors(obs).any(|actor| actor.combat.is_hitting_me);
        if rest && me.posture == PostureKind::Standing {
            idle.combat.posture = Some(Pose::Sit);
        } else if !rest && me.posture != PostureKind::Standing {
            idle.combat.posture = Some(Pose::Stand);
        } else if !rest && !casting {
            idle.locomotion = travel(obs);
        }
        idle
    }

    fn plan(&mut self, obs: &Obs) -> AgentIntent {
        let me = &obs.self_state;
        let mut idle = AgentIntent::default();
        if me.posture == PostureKind::Dead || me.status.unconscious {
            return idle;
        }
        idle.combat.auto_attack = me.auto_attack_on.then_some(false);
        if me.status.stunned {
            return idle;
        }
        match self.selection {
            Selection::Waiting { .. } | Selection::Suspended => return idle,
            Selection::ClearOnce => {
                idle.combat.target = Some(Target::Clear);
                return idle;
            }
            Selection::Ready => {}
        }
        let Some(role) = current_role(obs) else {
            return idle;
        };
        let chosen = opponent(obs, role, self.confirmed, self);
        if !matches!(obs.goal, Goal::AssistMember { .. }) {
            self.assisted = None;
            self.last_opponent = None;
        }
        if let Some(actor) = chosen {
            self.remember_opponent(obs, actor);
            if me.posture != PostureKind::Standing {
                idle.combat.posture = Some(Pose::Stand);
                return idle;
            }
            if obs.target.as_ref().map(key) != Some(key(actor)) {
                idle.combat.target = Some(self.pick(obs, actor));
                return idle;
            }
            let mut fight = AgentIntent {
                locomotion: stick(
                    key(actor),
                    actor.combat.melee_reach * 0.75,
                    role == Role::MeleeDps && self.rear.allows(actor.spawn_id, actor.revision),
                ),
                ..AgentIntent::default()
            };
            fight.combat.auto_attack = (!me.auto_attack_on).then_some(true);
            if obs.nav_hint.target_los != Some(false) {
                fight.combat.ability = skill(me, actor, role);
            }
            return fight;
        }
        if let Goal::Rest { target_hp_pct } = obs.goal {
            let rest = (self.mana_rest || me.hp_pct < target_hp_pct)
                && !actors(obs).any(|a| {
                    a.combat.is_hitting_me || (a.combat.goal_authorized && threatened_by(a))
                });
            idle.combat.posture = match (rest, me.posture) {
                (true, PostureKind::Standing) => Some(Pose::Sit),
                (false, PostureKind::Standing) | (true, PostureKind::Sitting) => None,
                _ => Some(Pose::Stand),
            };
            return idle;
        }
        if matches!(obs.goal, Goal::Idle) {
            return idle;
        }
        if me.posture != PostureKind::Standing {
            idle.combat.posture = Some(Pose::Stand);
            return idle;
        }
        if let Goal::AssistMember {
            member_spawn_id,
            member_revision,
            ..
        } = obs.goal
        {
            let who = (member_spawn_id, member_revision);
            if self
                .last_opponent
                .is_some_and(|old| !actors(obs).any(|a| key(a) == old && living(a)))
            {
                self.last_opponent = None;
            }
            let opponent = member_opponent(obs, who);
            // The member's attacks may be outside our observation range.
            if self.may_ask(obs, who) || opponent.is_some_and(|key| self.last_opponent != Some(key))
            {
                self.last_opponent = opponent;
                idle.combat.target = Some(Target::Assist {
                    member_spawn_id,
                    member_revision,
                });
                return idle;
            }
        }
        idle.locomotion = travel(obs);
        idle
    }
}

#[cfg(test)]
mod regroup;
#[cfg(test)]
mod ties;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActionOutcome, TickBatch};

    pub(super) fn input() -> AgentStepInput {
        let data: TickBatch =
            serde_json::from_str(include_str!("../fixtures/v1/ipc_tick_batch.json")).unwrap();
        let mut step = data.steps.into_iter().next().unwrap();
        step.obs =
            serde_json::from_str(include_str!("../fixtures/v1/observation_group.json")).unwrap();
        step.obs.action_outcomes.clear();
        step
    }

    fn advance(step: &mut AgentStepInput) {
        step.tick_id += 1;
        step.obs.tick_ms += 100;
        step.episode_reset = false;
        step.recurrent_reset = false;
        step.obs.action_outcomes.clear();
    }

    fn evidence(step: &mut AgentStepInput, origin_tick_id: u64, stage: Stage) {
        advance(step);
        step.obs.action_outcomes.push(ActionOutcome {
            origin_tick_id,
            head: ActionHead::Target,
            stage,
        });
    }

    fn assist() -> AgentStepInput {
        let mut step = input();
        step.obs.target = None;
        step.obs.nearby.retain(|a| a.kind == ActorKind::Player);
        step
    }

    #[test]
    fn assist_needs_settlement_and_failure_does_not_trigger_an_immediate_retry() {
        let mut step = assist();
        let mut policy = HeuristicMeleePolicy::default();
        let tick = step.tick_id;
        let first = policy.decide(&step);
        assert_eq!(first.combat.auto_attack, Some(false));
        assert!(matches!(
            first.combat.target,
            Some(Target::Assist {
                member_spawn_id: 8,
                member_revision: 3
            })
        ));
        assert_eq!(first.locomotion, Motion::Idle);
        assert_eq!(policy.decide(&step), AgentIntent::default());
        step.obs.self_state.auto_attack_on = false;
        step.obs.target = input().obs.target;
        evidence(&mut step, tick, Stage::Sent { command_seq: 6 });
        assert_eq!(policy.decide(&step), AgentIntent::default());
        evidence(
            &mut step,
            tick + 1,
            Stage::Confirmed(ConfirmationKind::TargetChanged),
        );
        assert_eq!(policy.decide(&step), AgentIntent::default());
        evidence(
            &mut step,
            tick,
            Stage::Confirmed(ConfirmationKind::TargetChanged),
        );
        let combat = policy.decide(&step);
        assert_eq!(combat.combat.auto_attack, Some(true));
        assert!(matches!(
            combat.locomotion,
            Motion::StickTarget {
                spawn_id: 91,
                revision: 12,
                behind: true,
                ..
            }
        ));
        advance(&mut step);
        step.obs.target = None;
        assert_eq!(policy.decide(&step), AgentIntent::default());
        advance(&mut step);
        step.obs.tick_ms += 3_000;
        let retry = policy.decide(&step);
        assert!(matches!(retry.combat.target, Some(Target::Assist { .. })));
        let next = step.tick_id;
        evidence(
            &mut step,
            next,
            Stage::Failed(crate::FeedbackKind::TargetDead),
        );
        assert_eq!(policy.decide(&step), AgentIntent::default());
        advance(&mut step);
        step.control_epoch += 1;
        step.recurrent_reset = true;
        assert!(matches!(
            policy.decide(&step).combat.target,
            Some(Target::Assist { .. })
        ));
    }

    #[test]
    fn assist_retries_three_seconds_after_settlement_without_a_visible_hit() {
        for (reply, stage) in [
            (None, Stage::TimedOut),
            (None, Stage::Confirmed(ConfirmationKind::TargetChanged)),
            (Some(8), Stage::Confirmed(ConfirmationKind::TargetChanged)),
        ] {
            let mut step = assist();
            step.obs.self_state.auto_attack_on = false;
            let mut policy = HeuristicMeleePolicy::default();
            let first = policy.decide(&step).combat.target;
            assert!(matches!(first, Some(Target::Assist { .. })));
            let tick = step.tick_id;
            advance(&mut step);
            step.obs.tick_ms += 4_000;
            assert_eq!(policy.decide(&step), AgentIntent::default());
            if let Some(id) = reply {
                step.obs.target = step.obs.nearby.iter().find(|a| a.spawn_id == id).cloned();
                assert!(step.obs.target.is_some());
            }
            evidence(&mut step, tick, stage);
            let settled = step.obs.tick_ms;
            if reply.is_none() {
                assert_eq!(policy.decide(&step).combat.target, Some(Target::Clear));
                let clear = step.tick_id;
                evidence(
                    &mut step,
                    clear,
                    Stage::Confirmed(ConfirmationKind::TargetChanged),
                );
            }
            assert_eq!(policy.decide(&step), AgentIntent::default());
            advance(&mut step);
            step.obs.tick_ms = settled + 2_999;
            assert_eq!(policy.decide(&step), AgentIntent::default());
            advance(&mut step);
            step.obs.tick_ms = settled + 3_000;
            assert_eq!(policy.decide(&step).combat.target, first);
        }
    }

    #[test]
    fn assist_stops_when_the_member_loses_its_spawn_or_leaves() {
        for leaves in [false, true] {
            let mut step = assist();
            step.obs.self_state.auto_attack_on = false;
            let mut policy = HeuristicMeleePolicy::default();
            assert!(matches!(
                policy.decide(&step).combat.target,
                Some(Target::Assist { .. })
            ));
            let tick = step.tick_id;
            evidence(
                &mut step,
                tick,
                Stage::Failed(crate::FeedbackKind::TargetDead),
            );
            assert_eq!(policy.decide(&step), AgentIntent::default());
            if leaves {
                step.obs.group.clear();
            } else {
                step.obs.group[0].spawn_id = None;
                step.obs.group[0].revision = None;
            }
            advance(&mut step);
            step.obs.tick_ms += 3_000;
            assert_eq!(policy.decide(&step), AgentIntent::default());
        }
    }

    #[test]
    fn a_new_member_hit_can_prompt_assist_before_the_retry_interval() {
        let mut step = assist();
        let mut policy = HeuristicMeleePolicy::default();
        let first = policy.decide(&step).combat.target;
        assert!(matches!(first, Some(Target::Assist { .. })));
        step.obs.self_state.auto_attack_on = false;
        let tick = step.tick_id;
        evidence(&mut step, tick, Stage::TimedOut);
        assert_eq!(policy.decide(&step).combat.target, Some(Target::Clear));
        let clear = step.tick_id;
        evidence(
            &mut step,
            clear,
            Stage::Confirmed(ConfirmationKind::TargetChanged),
        );
        assert_eq!(policy.decide(&step), AgentIntent::default());
        let mut npc = input().obs.target.unwrap();
        npc.combat.hitting_group_member = None;
        npc.combat.is_hitting_me = false;
        npc.combat.goal_authorized = false;
        step.obs.nearby.push(npc);
        let swing = |attacker_id| crate::AgentEvent::CombatHit {
            attacker_id: Some(attacker_id),
            defender_id: Some(91),
            damage: 1,
            is_melee: true,
            is_damage_shield: false,
        };
        advance(&mut step);
        step.obs.events = vec![swing(9)];
        assert_eq!(policy.decide(&step), AgentIntent::default());
        advance(&mut step);
        step.obs.events = vec![swing(8)];
        assert_eq!(policy.decide(&step).combat.target, first);
        let tick = step.tick_id;
        evidence(
            &mut step,
            tick,
            Stage::Rejected(crate::RejectionReason::QueueFull),
        );
        assert_eq!(policy.decide(&step), AgentIntent::default());
    }

    #[test]
    fn timeout_requires_a_confirmed_clear_before_any_optimistic_target_can_be_used() {
        let mut step = assist();
        let mut policy = HeuristicMeleePolicy::default();
        let tick = step.tick_id;
        assert!(policy.decide(&step).combat.target.is_some());
        step.obs.self_state.auto_attack_on = false;
        step.obs.target = input().obs.target;
        evidence(&mut step, tick, Stage::TimedOut);
        let clear = policy.decide(&step);
        assert_eq!(clear.combat.target, Some(Target::Clear));
        assert_eq!(clear.combat.auto_attack, None);
        let cleared = step.tick_id;
        advance(&mut step);
        assert_eq!(policy.decide(&step), AgentIntent::default());
        step.obs.target = None;
        evidence(
            &mut step,
            cleared,
            Stage::Confirmed(ConfirmationKind::TargetChanged),
        );
        assert_eq!(policy.decide(&step), AgentIntent::default());
    }

    #[test]
    fn a_conscious_player_at_zero_percent_can_act_until_control_is_lost() {
        let mut step = input();
        step.obs.self_state.hp_pct = 0;
        step.obs.self_state.auto_attack_on = false;
        let mut policy = HeuristicMeleePolicy::default();
        assert_eq!(policy.decide(&step).combat.auto_attack, Some(true));
        advance(&mut step);
        step.obs.self_state.status.unconscious = true;
        assert_eq!(policy.decide(&step), AgentIntent::default());
    }

    #[test]
    fn zero_percent_does_not_end_an_assist_or_chase() {
        let mut step = assist();
        step.obs.group[0].hp_pct = Some(0);
        assert!(matches!(
            HeuristicMeleePolicy::default().decide(&step).combat.target,
            Some(Target::Assist { .. })
        ));
        let mut step = input();
        step.obs.target.as_mut().unwrap().hp_pct = Some(0);
        step.obs.self_state.auto_attack_on = false;
        let intent = HeuristicMeleePolicy::default().decide(&step);
        assert_eq!(intent.combat.auto_attack, Some(true));
        assert!(matches!(
            intent.locomotion,
            Motion::StickTarget { spawn_id: 91, .. }
        ));
    }

    #[test]
    fn monk_prefers_the_best_trained_ready_strike_for_its_level() {
        use Ability::{DragonPunch, EagleStrike, FlyingKick, Kick, RoundKick, TigerClaw};
        let mut step = input();
        let me = &mut step.obs.self_state;
        me.class_id = 7;
        me.hp_pct = 100;
        me.abilities.retain(|s| {
            matches!(
                s.ability,
                Kick | RoundKick | TigerClaw | EagleStrike | DragonPunch | FlyingKick
            )
        });
        for state in &mut me.abilities {
            state.ready = true;
            state.has_skill = true;
            state.remaining_ms = 0;
        }
        let strike = |me: &SelfObs| skill(me, step.obs.target.as_ref().unwrap(), Role::MeleeDps);
        for (level, expected) in [
            (4, Kick),
            (5, RoundKick),
            (10, TigerClaw),
            (20, EagleStrike),
            (25, DragonPunch),
            (30, FlyingKick),
        ] {
            me.level = level;
            assert_eq!(strike(me), Some(expected), "level {level}");
        }
        for (blocked, next) in [
            (FlyingKick, DragonPunch),
            (DragonPunch, EagleStrike),
            (EagleStrike, TigerClaw),
            (TigerClaw, RoundKick),
            (RoundKick, Kick),
        ] {
            let state = me
                .abilities
                .iter_mut()
                .find(|s| s.ability == blocked)
                .unwrap();
            match blocked {
                FlyingKick => state.has_skill = false,
                DragonPunch => state.remaining_ms = 1,
                _ => state.ready = false,
            }
            assert_eq!(strike(me), Some(next));
        }
        me.abilities.iter_mut().for_each(|s| s.ready = false);
        assert_eq!(strike(me), None);
    }

    #[test]
    fn tank_recovers_a_victim_then_respects_readiness_while_chasing() {
        let mut step = input();
        step.obs.goal = Goal::EngageTarget {
            spawn_id: 91,
            revision: 12,
            role: Role::MainTank,
        };
        let mut policy = HeuristicMeleePolicy::default();
        let pull = policy.decide(&step);
        assert_eq!(pull.combat.ability, Some(Ability::Taunt));
        assert!(matches!(
            pull.locomotion,
            Motion::StickTarget { behind: false, .. }
        ));
        advance(&mut step);
        let hit = &mut step.obs.target.as_mut().unwrap().combat;
        hit.hitting_group_member = None;
        hit.is_hitting_me = true;
        step.obs.self_state.abilities[0].ready = true;
        assert_eq!(policy.decide(&step).combat.ability, None);
        advance(&mut step);
        step.obs.self_state.abilities[0].remaining_ms = 0;
        assert_eq!(policy.decide(&step).combat.ability, Some(Ability::Kick));
        advance(&mut step);
        step.obs.target.as_mut().unwrap().combat.in_melee_range = false;
        let chase = policy.decide(&step);
        assert!(matches!(
            chase.locomotion,
            Motion::StickTarget { spawn_id: 91, .. }
        ));
        assert_eq!(chase.combat.ability, None);
        advance(&mut step);
        step.obs.target.as_mut().unwrap().revision += 1;
        let halted = policy.decide(&step);
        assert_eq!(halted.combat.auto_attack, Some(false));
        assert_eq!(halted.locomotion, Motion::Idle);
    }

    #[test]
    fn camp_considers_before_selecting_and_honors_both_rust_verdicts() {
        let mut step = input();
        let solo: Obs =
            serde_json::from_str(include_str!("../fixtures/v1/observation_solo.json")).unwrap();
        step.obs.goal = solo.goal;
        step.obs.self_state = solo.self_state;
        step.obs.target = None;
        step.obs.nearby.retain(|a| a.spawn_id == 91);
        let actor = &mut step.obs.nearby[0];
        actor.con_known = false;
        actor.attackable = false;
        actor.combat.goal_authorized = false;
        let mut policy = HeuristicMeleePolicy::default();
        assert!(matches!(
            policy.decide(&step).combat.target,
            Some(Target::Consider {
                spawn_id: 91,
                revision: 12
            })
        ));
        advance(&mut step);
        assert!(policy.decide(&step).combat.target.is_none());
        advance(&mut step);
        step.obs.nearby[0].con_known = true;
        step.obs.nearby[0].attackable = true;
        assert!(policy.decide(&step).combat.target.is_none());
        advance(&mut step);
        step.obs.nearby[0].combat.goal_authorized = true;
        let select = policy.decide(&step);
        assert_eq!(
            select.combat.target,
            Some(Target::Select {
                spawn_id: 91,
                revision: 12
            })
        );
        assert_eq!(select.combat.auto_attack, None);
        assert_eq!(select.combat.ability, None);
        step.obs.target = step.obs.nearby.first().cloned();
        let tick = step.tick_id;
        evidence(
            &mut step,
            tick,
            Stage::Confirmed(ConfirmationKind::TargetChanged),
        );
        let hit = policy.decide(&step);
        assert_eq!(hit.combat.auto_attack, Some(true));
        assert_eq!(hit.combat.ability, Some(Ability::Kick));
    }

    #[test]
    fn a_healer_turns_attack_off_and_stands_to_cast_even_during_rest() {
        let mut step = input();
        step.obs.self_state.auto_attack_on = true;
        let mut policy = HeuristicMeleePolicy {
            healer: Some(false),
            ..HeuristicMeleePolicy::default()
        };
        let action = policy.decide(&step);
        assert_eq!(action.combat.auto_attack, Some(false));
        assert_eq!(action.combat.ability, None);
        assert_eq!(action.combat.target, None);
        assert_eq!(action.locomotion, Motion::Idle);
        advance(&mut step);
        step.obs.goal = Goal::Rest { target_hp_pct: 90 };
        step.obs.self_state.posture = PostureKind::Sitting;
        policy.healer = Some(true);
        assert_eq!(policy.decide(&step).combat.posture, Some(Pose::Stand));
        // A cast keeps the healer on the spot, and nothing else does.
        advance(&mut step);
        step.obs.self_state.posture = PostureKind::Standing;
        step.obs.goal = Goal::MoveTo {
            x: 100.,
            y: 0.,
            z: step.obs.self_state.pos[2],
            stop_radius: 3.,
        };
        assert_eq!(policy.decide(&step).locomotion, Motion::Idle);
        advance(&mut step);
        policy.healer = Some(false);
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::NavigateTo { .. }
        ));
    }

    #[test]
    fn automatic_mana_rest_sits_even_at_full_health() {
        let mut step = assist();
        step.obs.self_state.hp_pct = 100;
        step.obs.goal = Goal::Rest { target_hp_pct: 90 };
        let mut policy = HeuristicMeleePolicy {
            mana_rest: true,
            ..HeuristicMeleePolicy::default()
        };
        assert_eq!(policy.decide(&step).combat.posture, Some(Pose::Sit));
    }

    #[test]
    fn rest_yields_to_defense_and_only_standing_characters_engage() {
        let mut step = assist();
        step.obs.goal = Goal::Rest { target_hp_pct: 95 };
        let mut policy = HeuristicMeleePolicy::default();
        let rest = policy.decide(&step);
        assert_eq!(rest.combat.posture, Some(Pose::Sit));
        assert_eq!(rest.combat.auto_attack, Some(false));
        advance(&mut step);
        step.obs.self_state.posture = PostureKind::Sitting;
        step.obs.self_state.auto_attack_on = false;
        step.obs.target = input().obs.target;
        let stand = policy.decide(&step);
        assert_eq!(stand.combat.posture, Some(Pose::Stand));
        assert_eq!(stand.combat.auto_attack, None);
        assert_eq!(stand.locomotion, Motion::Idle);
        advance(&mut step);
        step.obs.self_state.posture = PostureKind::Standing;
        step.obs.goal = Goal::Idle;
        assert_eq!(policy.decide(&step).combat.auto_attack, Some(true));
        advance(&mut step);
        step.obs
            .target
            .as_mut()
            .unwrap()
            .combat
            .hitting_group_member = None;
        assert_eq!(policy.decide(&step), AgentIntent::default());
        advance(&mut step);
        step.obs.self_state.posture = PostureKind::Dead;
        step.obs.goal = Goal::MoveTo {
            x: 10.,
            y: 0.,
            z: 0.,
            stop_radius: 1.,
        };
        assert_eq!(policy.decide(&step), AgentIntent::default());
    }

    #[test]
    fn camp_arrival_on_a_slope_ends_navigation_inside_the_horizontal_radius() {
        let mut step = assist();
        step.obs.self_state.auto_attack_on = false;
        step.obs.goal = Goal::HoldCamp {
            x: 10.,
            y: 20.,
            z: 4.,
            radius: 40.,
            role: Role::Solo,
            filter: crate::CampFilter::default(),
        };
        let mut policy = HeuristicMeleePolicy::default();
        step.obs.self_state.pos = [10., 60.1, 12.];
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::NavigateTo { .. }
        ));
        // At 39.21 horizontal units this is 40.09 units in three dimensions.
        for y in [60., 59.21, 58.58] {
            advance(&mut step);
            step.obs.self_state.pos = [10., y, 12.354];
            assert_eq!(policy.decide(&step).locomotion, Motion::Idle);
        }
    }

    #[test]
    fn point_arrival_at_floor_height_ignores_the_standing_offset() {
        let mut step = assist();
        step.obs.self_state.auto_attack_on = false;
        step.obs.goal = Goal::MoveTo {
            x: 10.,
            y: -2.,
            z: 0.,
            stop_radius: 0.5,
        };
        let mut policy = HeuristicMeleePolicy::default();
        step.obs.self_state.pos = [9.49, -2., 3.75];
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::NavigateTo { .. }
        ));
        // Near the same horizontal point, but still one storey below it.
        advance(&mut step);
        step.obs.self_state.pos = [9.75, -2., -12.];
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::NavigateTo { .. }
        ));
        for x in [9.5, 9.75, 10.] {
            advance(&mut step);
            step.obs.self_state.pos = [x, -2., 3.75];
            assert_eq!(policy.decide(&step).locomotion, Motion::Idle);
        }
    }

    #[test]
    fn navigation_stops_at_the_requested_radius_or_when_a_member_is_replaced() {
        let mut step = assist();
        step.obs.self_state.auto_attack_on = false;
        let mut policy = HeuristicMeleePolicy::default();
        step.obs.goal = Goal::MoveTo {
            x: 10.,
            y: 0.,
            z: 0.,
            stop_radius: 1.,
        };
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::NavigateTo { .. }
        ));
        advance(&mut step);
        step.obs.self_state.pos = [9., 0., 0.];
        assert_eq!(policy.decide(&step).locomotion, Motion::Idle);
        advance(&mut step);
        step.obs.goal = Goal::FollowMember {
            member_spawn_id: 8,
            member_revision: 3,
            distance: 1.,
        };
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::StickTarget {
                spawn_id: 8,
                revision: 3,
                behind: false,
                ..
            }
        ));
        advance(&mut step);
        step.obs.group[0].revision = Some(4);
        assert_eq!(policy.decide(&step), AgentIntent::default());
    }

    #[test]
    fn a_full_nearby_list_does_not_hide_a_pinned_follow_member() {
        let mut step = assist();
        step.obs.goal = Goal::FollowMember {
            member_spawn_id: 8,
            member_revision: 3,
            distance: 4.,
        };
        step.obs.self_state.auto_attack_on = false;
        let mut bystander = step.obs.nearby[0].clone();
        bystander.is_group_member = false;
        step.obs.nearby = (0..crate::MAX_NEARBY_ACTORS)
            .map(|index| ActorObs {
                spawn_id: 100 + u16::try_from(index).unwrap(),
                ..bystander.clone()
            })
            .collect();
        step.obs.group[0].distance = None;
        step.obs.group[0].pos = Some([0., 40., 0.]);
        let mut policy = HeuristicMeleePolicy::default();
        let follow = policy.decide(&step);
        assert_eq!(follow.combat.target, None);
        assert_eq!(
            follow.locomotion,
            Motion::StickTarget {
                spawn_id: 8,
                revision: 3,
                desired_range: 4.,
                behind: false,
            }
        );
        for pos in [Some([0., 4., 0.]), None, Some([f32::INFINITY, 0., 0.])] {
            advance(&mut step);
            step.obs.group[0].pos = pos;
            assert_eq!(policy.decide(&step).locomotion, Motion::Idle);
        }
    }

    #[test]
    fn a_pinned_or_confirmed_assisted_target_can_be_considered_before_it_becomes_eligible() {
        for assisted in [true, false] {
            let mut step = assist();
            step.obs.self_state.auto_attack_on = false;
            let mut policy = HeuristicMeleePolicy::default();
            if assisted {
                assert!(matches!(
                    policy.decide(&step).combat.target,
                    Some(Target::Assist { .. })
                ));
                let tick = step.tick_id;
                evidence(
                    &mut step,
                    tick,
                    Stage::Confirmed(ConfirmationKind::TargetChanged),
                );
            } else {
                step.obs.goal = Goal::EngageTarget {
                    spawn_id: 91,
                    revision: 12,
                    role: Role::Solo,
                };
            }
            let mut actor = input().obs.target.unwrap();
            actor.attackable = false;
            actor.combat.goal_authorized = false;
            actor.con_known = false;
            actor.con_color = None;
            step.obs.target = Some(actor);
            let considered = policy.decide(&step);
            let query = Some(Target::Consider {
                spawn_id: 91,
                revision: 12,
            });
            assert_eq!(considered.combat.target, query);
            assert_eq!(considered.combat.auto_attack, None);
            for _ in 1..10 {
                advance(&mut step);
                assert_eq!(policy.decide(&step), AgentIntent::default());
            }
            advance(&mut step);
            assert_eq!(policy.decide(&step).combat.target, query);
            advance(&mut step);
            step.obs.target = input().obs.target;
            assert_eq!(policy.decide(&step).combat.auto_attack, Some(true));
        }
    }

    #[test]
    fn solo_camp_switches_from_a_distant_opponent_to_a_melee_attacker() {
        let mut step = input();
        let obs = &mut step.obs;
        obs.group.clear();
        obs.goal = Goal::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: 40.,
            role: Role::Solo,
            filter: crate::CampFilter::default(),
        };
        obs.self_state.auto_attack_on = true;
        obs.self_state.status.stuck = true;
        obs.nav_hint.target_los = Some(false);
        let target = obs.target.as_mut().unwrap();
        target.combat.hitting_group_member = None;
        target.combat.is_hitting_me = false;
        let mut attacker = target.clone();
        attacker.spawn_id = 92;
        attacker.combat.is_hitting_me = true;
        attacker.combat.in_melee_range = true;
        attacker.distance = 3.;
        target.distance = 35.;
        target.combat.in_melee_range = false;
        obs.nearby = vec![attacker];
        let intent = HeuristicMeleePolicy::default().decide(&step);
        assert_eq!(intent.combat.auto_attack, Some(false));
        assert_eq!(
            intent.combat.target,
            Some(Target::Select {
                spawn_id: 92,
                revision: 12,
            })
        );
    }
    #[test]
    fn solo_camp_keeps_an_active_opponent_when_its_latest_swing_expires() {
        use crate::{CampFilter, ConColor, LatestVictims, TargetEvidence};
        use eq_network_game::combat::Consideration;
        use std::time::Duration;

        let mut step = input();
        step.obs.goal = Goal::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: 40.,
            role: Role::Solo,
            filter: CampFilter::default(),
        };
        step.obs.group.clear();
        let current = step.obs.target.as_ref().unwrap();
        let mut add = current.clone();
        add.spawn_id = 92;
        let admission = step.obs.admission_id;
        let me = step.obs.self_state.spawn_id;
        let mut victims = LatestVictims::new(admission);
        victims.record(
            admission,
            key(current),
            Some((me, admission)),
            Duration::ZERO,
        );
        victims.record(
            admission,
            key(&add),
            Some((me, admission)),
            Duration::from_secs(4),
        );
        step.obs.nearby = vec![add];
        let mut policy = HeuristicMeleePolicy::default();
        for ms in [4_900, 5_000] {
            step.obs.tick_ms = ms;
            for actor in step.obs.target.iter_mut().chain(&mut step.obs.nearby) {
                victims.project(admission, Duration::from_millis(ms), actor, me, &[]);
                let facts = TargetEvidence {
                    player_pet: false,
                    merchant: false,
                    assisted: None,
                    considered: Some((
                        actor.revision,
                        Consideration {
                            target_id: actor.spawn_id,
                            faction: 6,
                            color: ConColor::Blue,
                            hit_points: None,
                        },
                    )),
                };
                assert!(step.obs.goal.assess(actor, facts));
            }
            assert_eq!(
                step.obs.target.as_ref().unwrap().combat.is_hitting_me,
                ms < 5_000
            );
            assert!(step.obs.nearby[0].combat.is_hitting_me);
            let intent = policy.decide(&step);
            assert_eq!(intent.combat.target, None);
            assert_eq!(intent.combat.auto_attack, None);
            assert!(matches!(
                intent.locomotion,
                Motion::StickTarget {
                    spawn_id: 91,
                    revision: 12,
                    ..
                }
            ));
            advance(&mut step);
        }

        // A target losing permission must still yield to the remaining add.
        step.obs.target.as_mut().unwrap().combat.goal_authorized = false;
        let switch = policy.decide(&step);
        assert_eq!(switch.combat.auto_attack, Some(false));
        assert_eq!(
            switch.combat.target,
            Some(Target::Select {
                spawn_id: 92,
                revision: 12
            })
        );
    }

    #[test]
    fn a_tank_peels_an_add_but_a_damage_dealer_keeps_the_confirmed_opponent() {
        for role in [Role::MainTank, Role::MeleeDps] {
            let mut step = input();
            step.obs.goal = Goal::HoldCamp {
                x: 0.,
                y: 0.,
                z: 0.,
                radius: 50.,
                role,
                filter: crate::CampFilter::default(),
            };
            let current = step.obs.target.as_mut().unwrap();
            current.combat.hitting_group_member = None;
            current.combat.is_hitting_me = true;
            let mut add = current.clone();
            add.spawn_id = 92;
            add.combat.hitting_group_member = Some(8);
            add.combat.is_hitting_me = false;
            step.obs.nearby.push(add);
            let intent = HeuristicMeleePolicy::default().decide(&step);
            if role == Role::MainTank {
                assert_eq!(
                    intent.combat.target,
                    Some(Target::Select {
                        spawn_id: 92,
                        revision: 12
                    })
                );
                assert_eq!(intent.combat.ability, None);
            } else {
                assert_eq!(intent.combat.target, None);
                assert!(matches!(
                    intent.locomotion,
                    Motion::StickTarget {
                        spawn_id: 91,
                        behind: false,
                        ..
                    }
                ));
            }
        }
    }

    #[test]
    fn crossing_the_path_or_retreating_yourself_does_not_make_a_runner() {
        let step = input();
        let mut actor = step.obs.target.unwrap();
        actor.combat.hitting_group_member = None;
        actor.hp_pct = Some(25);
        actor.pos = [0., 4., 0.];
        for (velocity, expected) in [
            ([0., 0., 0.], false),
            ([2., 0., 0.], false),
            ([0., -2., 0.], false),
            ([0., 2., 0.], true),
        ] {
            actor.vel = velocity;
            assert_eq!(crate::goal::fleeing(&actor, [0.; 3]), expected);
        }
        actor.hp_pct = Some(26);
        assert!(!crate::goal::fleeing(&actor, [0.; 3]));
        actor.hp_pct = None;
        assert!(!crate::goal::fleeing(&actor, [0.; 3]));
    }

    fn tank_chasing_a_runner() -> AgentStepInput {
        let mut step = input();
        step.obs.goal = Goal::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: 80.,
            role: Role::MainTank,
            filter: crate::CampFilter::default(),
        };
        let runner = step.obs.target.as_mut().unwrap();
        runner.hp_pct = Some(12);
        runner.combat.hitting_group_member = None;
        runner.vel = [0., 6., 0.];
        let mut other = runner.clone();
        other.spawn_id = 92;
        other.hp_pct = Some(100);
        other.vel = [0.; 3];
        step.obs.nearby = vec![other];
        step
    }

    #[test]
    fn a_tank_finishes_a_runner_before_starting_a_fresh_fight() {
        let mut step = tank_chasing_a_runner();
        let other = &mut step.obs.nearby[0];
        other.pos = [0., 60., 0.];
        other.distance = 60.;
        other.combat.in_melee_range = false;
        let intent = HeuristicMeleePolicy::default().decide(&step);
        assert_eq!(intent.combat.target, None);
        assert!(matches!(
            intent.locomotion,
            Motion::StickTarget { spawn_id: 91, .. }
        ));

        // Even if the fresh opponent is already selected, the runner comes first.
        std::mem::swap(step.obs.target.as_mut().unwrap(), &mut step.obs.nearby[0]);
        assert_eq!(
            HeuristicMeleePolicy::default().decide(&step).combat.target,
            Some(Target::Select {
                spawn_id: 91,
                revision: 12
            })
        );
    }

    #[test]
    fn a_tank_leaves_a_runner_to_defend_a_group_member_or_itself() {
        for victim in [Some(8), None] {
            let mut step = tank_chasing_a_runner();
            let combat = &mut step.obs.nearby[0].combat;
            combat.hitting_group_member = victim;
            combat.is_hitting_me = victim.is_none();
            assert_eq!(
                HeuristicMeleePolicy::default().decide(&step).combat.target,
                Some(Target::Select {
                    spawn_id: 92,
                    revision: 12
                })
            );
        }
    }

    #[test]
    fn a_damage_dealer_switches_to_a_runner_while_the_tank_keeps_the_fight() {
        for role in [Role::MainTank, Role::MeleeDps] {
            let mut step = input();
            step.obs.goal = Goal::AssistMember {
                member_spawn_id: 8,
                member_revision: 3,
                role,
            };
            let mut runner = step.obs.target.clone().unwrap();
            runner.spawn_id = 92;
            runner.hp_pct = Some(25);
            runner.combat.hitting_group_member = None;
            runner.combat.is_hitting_me = false;
            runner.pos = step.obs.self_state.pos;
            runner.pos[0] += 12.;
            runner.vel = [2., 0., 0.];
            step.obs.nearby.push(runner);
            let intent = HeuristicMeleePolicy::default().decide(&step);
            assert_eq!(
                intent.combat.target,
                (role == Role::MeleeDps).then_some(Target::Select {
                    spawn_id: 92,
                    revision: 12
                })
            );
        }
    }

    #[test]
    fn the_damage_dealer_assists_again_as_soon_as_the_runner_dies() {
        let mut step = assist();
        let mut policy = HeuristicMeleePolicy::default();
        let origin = step.tick_id;
        assert!(matches!(
            policy.decide(&step).combat.target,
            Some(Target::Assist { .. })
        ));
        step.obs.target = input().obs.target;
        evidence(
            &mut step,
            origin,
            Stage::Confirmed(ConfirmationKind::TargetChanged),
        );
        let runner = step.obs.target.as_mut().unwrap();
        runner.hp_pct = Some(10);
        runner.combat.hitting_group_member = None;
        runner.vel = [0., 1., 0.];
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::StickTarget { .. }
        ));
        advance(&mut step);
        step.obs.target = None;
        assert!(matches!(
            policy.decide(&step).combat.target,
            Some(Target::Assist {
                member_spawn_id: 8,
                ..
            })
        ));
    }

    #[test]
    fn an_assist_expires_on_death_loss_revocation_or_replacement() {
        for change in 0..4 {
            let mut step = assist();
            let mut policy = HeuristicMeleePolicy::default();
            let origin = step.tick_id;
            assert!(matches!(
                policy.decide(&step).combat.target,
                Some(Target::Assist { .. })
            ));
            step.obs.target = input().obs.target;
            evidence(
                &mut step,
                origin,
                Stage::Confirmed(ConfirmationKind::TargetChanged),
            );
            assert!(matches!(
                policy.decide(&step).locomotion,
                Motion::StickTarget { spawn_id: 91, .. }
            ));
            assert_eq!(policy.confirmed.unwrap().target, (91, 12));
            advance(&mut step);
            match change {
                0 => step.obs.target.as_mut().unwrap().posture = PostureKind::Dead,
                1 => step.obs.target = None,
                2 => step.obs.target.as_mut().unwrap().combat.goal_authorized = false,
                _ => {
                    policy.selection = Selection::Waiting {
                        tick: step.tick_id,
                        action: Target::Assist {
                            member_spawn_id: 8,
                            member_revision: 3,
                        },
                    };
                    step.obs.target.as_mut().unwrap().spawn_id = 92;
                    let next = step.tick_id;
                    evidence(
                        &mut step,
                        next,
                        Stage::Confirmed(ConfirmationKind::TargetChanged),
                    );
                }
            }
            let next = policy.decide(&step);
            assert!(!matches!(
                next.locomotion,
                Motion::StickTarget { spawn_id: 91, .. }
            ));
            assert_eq!(
                policy.confirmed.map(|a| a.target),
                (change == 3).then_some((92, 12))
            );
        }
    }

    #[test]
    fn a_free_damage_dealer_asks_the_member_which_of_two_attackers_to_fight() {
        let mut step = input();
        step.obs.goal = Goal::AssistMember {
            member_spawn_id: 8,
            member_revision: 3,
            role: Role::MeleeDps,
        };
        let far = step.obs.target.take().unwrap();
        let mut near = far.clone();
        near.spawn_id = 92;
        near.distance = 1.;
        near.combat.hitting_group_member = None;
        near.combat.is_hitting_me = true;
        step.obs
            .nearby
            .retain(|actor| actor.spawn_id != far.spawn_id);
        step.obs.nearby.extend([far.clone(), near]);
        let nearest = Some(Target::Select {
            spawn_id: 92,
            revision: 12,
        });

        let mut policy = HeuristicMeleePolicy::default();
        let origin = step.tick_id;
        let ask = policy.decide(&step);
        assert!(matches!(
            ask.combat.target,
            Some(Target::Assist {
                member_spawn_id: 8,
                member_revision: 3
            })
        ));
        // A failed assist leaves local evidence intact. Prefer the visible
        // attacker of the tank, or the nearer one if both attack the helper.
        for tank_hit in [true, false] {
            let mut silent = step.clone();
            let mut alone = HeuristicMeleePolicy::default();
            assert_eq!(alone.decide(&step), ask);
            evidence(
                &mut silent,
                origin,
                Stage::Failed(crate::FeedbackKind::TargetDead),
            );
            let attacker = silent
                .obs
                .nearby
                .iter_mut()
                .find(|a| a.spawn_id == 91)
                .unwrap();
            attacker.combat.hitting_group_member = tank_hit.then_some(8);
            attacker.combat.is_hitting_me = !tank_hit;
            assert_eq!(
                alone.decide(&silent).combat.target,
                Some(Target::Select {
                    spawn_id: if tank_hit { 91 } else { 92 },
                    revision: 12
                })
            );
        }

        step.obs.target = Some(far);
        evidence(
            &mut step,
            origin,
            Stage::Confirmed(ConfirmationKind::TargetChanged),
        );
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::StickTarget { spawn_id: 91, .. }
        ));

        advance(&mut step);
        step.obs
            .nearby
            .iter_mut()
            .find(|a| a.spawn_id == 92)
            .unwrap()
            .distance = 3.;
        assert!(matches!(
            policy.decide(&step).locomotion,
            Motion::StickTarget { spawn_id: 91, .. }
        ));

        // A single attacker needs no question.
        step.obs.target = None;
        step.obs.nearby.retain(|a| a.spawn_id != 91);
        assert_eq!(
            HeuristicMeleePolicy::default().decide(&step).combat.target,
            nearest
        );
    }

    #[test]
    fn a_model_rear_request_respects_the_live_victim_and_its_revision() {
        let mut step = input();
        let mut guard = crate::steering::RearGuard::default();
        step.obs.target.as_mut().unwrap().combat.is_hitting_me = true;
        guard.observe(&step.obs);
        step.obs.target.as_mut().unwrap().combat.is_hitting_me = false;
        for (ms, revision, allowed) in [
            (501, 12, false),
            (501, 13, true),
            (3499, 12, false),
            (3500, 12, true),
        ] {
            step.obs.tick_ms = ms;
            guard.observe(&step.obs);
            let mut motion = stick((91, revision), 9., true);
            guard.constrain(&mut motion);
            assert_eq!(motion, stick((91, revision), 9., allowed));
        }
    }

    #[test]
    fn a_turning_attacker_keeps_the_helper_in_front_until_three_quiet_seconds() {
        let mut step = input();
        let mut policy = HeuristicMeleePolicy::default();
        for i in 0..=230 {
            let actor = step.obs.target.as_mut().unwrap();
            actor.combat.hitting_group_member = None;
            actor.combat.is_hitting_me = i < 200;
            actor.heading = if i % 15 < 7 { 98. } else { 354. };
            let intent = policy.decide(&step);
            let Motion::StickTarget { behind, .. } = intent.locomotion else {
                panic!("{intent:?}")
            };
            assert_eq!(behind, i >= 229, "tick {i}");
            advance(&mut step);
        }
    }

    #[test]
    fn failed_reconciliation_stops_instead_of_repeating_clear_or_assist() {
        let mut policy = HeuristicMeleePolicy::default();
        let mut step = assist();
        step.obs.self_state.auto_attack_on = false;
        assert!(matches!(
            policy.decide(&step).combat.target,
            Some(Target::Assist { .. })
        ));
        let request = step.tick_id;
        evidence(&mut step, request, Stage::TimedOut);
        assert_eq!(policy.decide(&step).combat.target, Some(Target::Clear));
        let clear = step.tick_id;
        evidence(&mut step, clear, Stage::TimedOut);
        assert_eq!(policy.decide(&step), AgentIntent::default());
        step.obs.target = input().obs.target;
        evidence(
            &mut step,
            request,
            Stage::Confirmed(ConfirmationKind::TargetChanged),
        );
        assert_eq!(policy.decide(&step), AgentIntent::default());
    }

    #[test]
    fn unknown_camp_targets_take_turns_even_when_replies_are_missing() {
        let mut policy = HeuristicMeleePolicy::default();
        let mut step = input();
        step.obs.goal = Goal::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: 10.,
            role: Role::Solo,
            filter: crate::CampFilter::default(),
        };
        let mut actor = step.obs.target.take().unwrap();
        actor.con_known = false;
        actor.attackable = false;
        actor.combat.goal_authorized = false;
        step.obs.nearby = [13, 11, 12]
            .map(|spawn_id| ActorObs {
                spawn_id,
                ..actor.clone()
            })
            .into();
        for expected in [11, 12, 13, 11] {
            assert_eq!(
                policy.decide(&step).combat.target,
                Some(Target::Consider {
                    spawn_id: expected,
                    revision: 12
                })
            );
            advance(&mut step);
            step.obs.tick_ms += 900;
        }
    }

    fn unknown_target() -> Obs {
        let mut obs = assist().obs;
        let mut npc = input().obs.target.unwrap();
        npc.name = "rat".into();
        npc.con_known = false;
        npc.con_color = None;
        npc.attackable = false;
        npc.combat.goal_authorized = false;
        npc.combat.hitting_group_member = None;
        obs.target = Some(npc);
        obs
    }

    #[test]
    fn only_a_confirmed_assist_can_fill_an_unoccupied_model_head() {
        let obs = unknown_target();
        let confirmed = Some(AssistSelection {
            member: (8, 3),
            target: (91, 12),
        });
        let mut schedule = AutoConsider::default();
        let mut intent = AgentIntent::default();
        intent.combat.auto_attack = Some(false);
        schedule.augment(&obs, &obs, None, &mut intent);
        assert_eq!(intent.combat.target, None);
        let mut stale = obs.clone();
        stale.group[0].revision = Some(4);
        schedule.augment(&obs, &stale, confirmed, &mut intent);
        assert_eq!(intent.combat.target, None);
        let mut duplicate = obs.clone();
        duplicate.group.push(obs.group[0].clone());
        schedule.augment(&obs, &duplicate, confirmed, &mut intent);
        assert_eq!(intent.combat.target, None);
        intent.combat.target = Some(Target::Clear);
        schedule.augment(&obs, &obs, confirmed, &mut intent);
        assert_eq!(intent.combat.target, Some(Target::Clear));
        intent.combat.target = None;
        schedule.augment(&obs, &obs, confirmed, &mut intent);
        assert_eq!(
            intent.combat.target,
            Some(Target::Consider {
                spawn_id: 91,
                revision: 12
            })
        );
        assert_eq!(intent.combat.auto_attack, Some(false));
    }

    #[test]
    fn changed_or_invalid_actors_never_consume_the_query_budget() {
        let mut obs = unknown_target();
        obs.goal = Goal::EngageTarget {
            spawn_id: 91,
            revision: 12,
            role: Role::Solo,
        };
        let mut schedule = AutoConsider::default();
        let mut intent = AgentIntent::default();
        let mut replaced = obs.clone();
        replaced.target.as_mut().unwrap().revision += 1;
        let mut known = obs.clone();
        known.target.as_mut().unwrap().con_known = true;
        let mut dead = obs.clone();
        dead.target.as_mut().unwrap().hp_pct = Some(0);
        dead.target.as_mut().unwrap().posture = PostureKind::Dead;
        let mut foreign = obs.clone();
        foreign.admission_id += 1;
        let mut conflict = obs.clone();
        conflict.nearby.push(replaced.target.clone().unwrap());
        for other in [replaced, known, dead, foreign, conflict] {
            schedule.augment(&obs, &other, None, &mut intent);
            schedule.augment(&other, &obs, None, &mut intent);
            assert_eq!(intent.combat.target, None);
        }
        schedule.augment(&obs, &obs, None, &mut intent);
        assert_eq!(
            intent.combat.target,
            Some(Target::Consider {
                spawn_id: 91,
                revision: 12
            })
        );
    }

    #[test]
    fn camp_rotation_filters_names_and_uses_live_time_even_when_a_reply_is_late() {
        let mut obs = unknown_target();
        obs.goal = Goal::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: 10.,
            role: Role::Solo,
            filter: crate::CampFilter {
                excluded_names: vec!["GUARD".into()],
                ..crate::CampFilter::default()
            },
        };
        let rat = obs.target.take().unwrap();
        obs.nearby = vec![
            ActorObs {
                spawn_id: 90,
                name: "Guard".into(),
                ..rat.clone()
            },
            ActorObs {
                spawn_id: 92,
                ..rat.clone()
            },
            rat,
        ];
        let mut schedule = AutoConsider::default();
        let mut query = |ms| {
            let mut live = obs.clone();
            live.tick_ms = ms;
            let mut source = live.clone();
            source.tick_ms -= 60;
            let mut intent = AgentIntent::default();
            schedule.augment(&source, &live, None, &mut intent);
            intent.combat.target
        };
        let first = Some(Target::Consider {
            spawn_id: 91,
            revision: 12,
        });
        assert_eq!(query(500), first);
        assert_eq!(query(1499), None);
        assert_eq!(
            query(1500),
            Some(Target::Consider {
                spawn_id: 92,
                revision: 12
            })
        );
        assert_eq!(query(2500), first);
    }
}
