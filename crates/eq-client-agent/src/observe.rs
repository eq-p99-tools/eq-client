//! Build one decision snapshot from immutable world facts and the ordered
//! deltas received before that decision. No queries run against game servers.

use crate::{
    ActionOutcome, ActorEvidence, ActorGap, AgentObservation, AssistSelection, EventRing,
    GoalDirective, GoalSource, NavHintObs, OBS_SCHEMA_VERSION, ObservedActors, ResourceGap,
    observed_resources,
};
use eq_client_core::world::{ClientWorld, Spawn};
use std::time::{Duration, Instant};

/// Raise this whenever the meaning of an observed value changes, even
/// when the trajectory wire format stays the same.
pub(crate) const OBSERVATION_REVISION: u32 = 5;

/// Facts supplied by the host for the current simulation tick.
pub struct ObservationInput {
    /// Simulation instant used by recovery and duration estimates.
    pub now: Instant,
    /// Host clock shared with the event feed and latest-victim tracker.
    pub elapsed: Duration,
    /// Measured EQ-axis movement, in units per second.
    pub velocity: [f32; 3],
    /// The movement owner detected a lack of progress.
    pub stuck: bool,
    /// Independent combat evidence beyond auto-attack and current victims.
    pub in_combat: bool,
    /// Current admission's confirmed assist result, if still applicable.
    pub assisted: Option<AssistSelection>,
    /// Geometry measured from this snapshot's player position and heading.
    pub nav_hint: NavHintObs,
    /// Current water regions for the host-only pursuit rule.
    pub water: Option<eq_client_movement::driver::SwimCheck>,
    /// Spawn and revision checked by any target-specific navigation query.
    pub nav_target: Option<(u16, u64)>,
}

impl ObservationInput {
    fn project<R: Into<crate::ModelRadius>>(
        &self,
        world: &ClientWorld,
        source: &mut GoalSource,
        evidence: &ActorEvidence,
        resources: &crate::ObservedResources,
        radius: impl Fn(&Spawn) -> R,
    ) -> Result<ObservedActors, ObservationGap> {
        // A rest transition projects twice. Keep only the final pass.
        let mut pulls = source.pull_candidates.take();
        if let Some(keys) = &mut pulls {
            keys.clear();
        }
        let (goal, mut pursuit) = source.pursuit(
            self.elapsed,
            &resources.self_state,
            &resources.group,
            &evidence.victims,
            world,
        );
        let hold = pursuit.hold;
        let seen = evidence.actors_with_roster(
            world,
            (self.now, self.elapsed),
            (goal, self.assisted, hold),
            &resources.group,
            radius,
            |actor, facts| {
                pursuit.assess(actor, facts, self.requires_swim(world, actor));
                // The same visible actors supply both decisions. Only the
                // model's list is truncated after this callback.
                if let Some(keys) = &mut pulls
                    && let GoalDirective::HoldCamp { filter, .. } = goal
                    && filter.permits_pull(actor)
                {
                    keys.push((actor.spawn_id, actor.revision));
                }
            },
        );
        source.pull_candidates = pulls;
        seen.ok_or(ObservationGap::Admission)
    }

    fn requires_swim(&self, world: &ClientWorld, actor: &crate::ActorObs) -> bool {
        actor.kind == crate::ActorKind::Npc
            && self
                .water
                .as_ref()
                .is_some_and(|water| water.at_actor(world, actor.spawn_id, self.now))
    }
}

/// Why the host must withhold a decision and seek fresh evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObservationGap {
    /// An essential player fact was unavailable.
    Resources(ResourceGap),
    /// Missing zone, admission, matching actor evidence or player body.
    Admission,
    /// Still awaiting the admission's initial control state.
    Stun,
    /// A required fact for the selected actor is missing.
    Selected(ActorGap),
    /// Selection is pending, hidden or no longer matches the current actor.
    Selection,
    /// Some current attackers cannot be surfaced to the policy.
    UnlistedThreats(usize),
    /// No eligible actor was found, but some living NPCs were incomplete.
    GoalTarget,
    /// Invalid clearance samples or a target query about another incarnation.
    Navigation,
    /// Elapsed milliseconds cannot be represented by the schema.
    Clock,
    /// Events beyond the bounded interval. That interval has been discarded.
    Events(usize),
}

/// Project a tick for either host. Use the same admission's evidence, event
/// feed, settled outcomes and model-radius resolver. A death observation is
/// terminal for recording and must never be dispatched for gameplay.
///
/// # Errors
/// On a gap revoke pending decisions. Retry only on fresh evidence. Deltas
/// remain pending except for an overrun reported by the event feed. A real
/// attack interrupts automatic rest even when its actor cannot be published.
pub fn observe<R: Into<crate::ModelRadius>>(
    world: &ClientWorld,
    goals: &mut GoalSource,
    evidence: &ActorEvidence,
    tick: ObservationInput,
    radius: impl Fn(&Spawn) -> R,
    events: &mut EventRing,
    settled: &mut Vec<ActionOutcome>,
) -> Result<AgentObservation, ObservationGap> {
    let admission_id = world
        .session_id()
        .filter(|_| !world.zone().is_empty())
        .ok_or(ObservationGap::Admission)?;
    let tick_ms = u64::try_from(tick.elapsed.as_millis()).map_err(|_| ObservationGap::Clock)?;
    let resources = observed_resources(world, tick.now, tick.velocity, tick.stuck)
        .map_err(ObservationGap::Resources)?;
    goals.overflow = 0;
    let actors = if world.is_dead() {
        goals.chases = crate::goal::Chases::default();
        // The world has revoked gameplay authority. No actor is eligible.
        ObservedActors {
            goal_has_live_target: Some(false),
            ..ObservedActors::default()
        }
    } else {
        let project = |source: &mut GoalSource| {
            tick.project(world, source, evidence, &resources, &radius)
        };
        let seen = project(goals)?;
        let resting = matches!(goals.active(), GoalDirective::Rest { .. });
        let blocked = tick.in_combat
            || resources.self_state.auto_attack_on
            || seen.threatened(&goals.hold)
            || seen.goal_has_live_target.is_none()
            || !resources.stun_known;
        let attacked = goals.chases.active
            || seen.under_attack
            || evidence.victims.rest_interrupted(tick.elapsed);
        let goal = goals.update_combat(resources.self_state.hp_pct, blocked, attacked);
        let missing = seen.incomplete_threats;
        if missing > 0 {
            return Err(ObservationGap::UnlistedThreats(missing));
        }
        if !resources.stun_known {
            return Err(ObservationGap::Stun);
        }
        if let Some(gap) = seen.target_gap {
            return Err(ObservationGap::Selected(gap));
        }
        // Self is already represented by self_state. The player may have no
        // separate zone spawn. Only an acknowledged self selection qualifies,
        // and absence from the actor list is never a clear receipt.
        let selected_self =
            world.target_intent().and_then(|t| t.spawn_id) == Some(resources.self_state.spawn_id);
        if !selected_self && world.target().selected != seen.target.as_ref().map(|a| a.spawn_id) {
            return Err(ObservationGap::Selection);
        }
        // Re-evaluate authorization only on a transition. This includes
        // eligible actors beyond the nearby limit for reward accounting.
        if resting == matches!(goal, GoalDirective::Rest { .. }) {
            seen
        } else {
            project(goals)?
        }
    };
    goals.overflow = actors.overflow;
    let goal_has_live_target = actors
        .goal_has_live_target
        .ok_or(ObservationGap::GoalTarget)?;
    let nav = tick.nav_hint;
    if nav.clearance_rays.iter().any(|r| !(0.0..=50.0).contains(r))
        || ((nav.target_los.is_some() || nav.target_reachable.is_some())
            && actors
                .target
                .as_ref()
                .is_none_or(|a| tick.nav_target != Some((a.spawn_id, a.revision))))
    {
        return Err(ObservationGap::Navigation);
    }
    Ok(AgentObservation {
        schema_version: OBS_SCHEMA_VERSION,
        tick_ms,
        admission_id,
        zone: world.zone().to_owned(),
        goal: goals.active().clone(),
        goal_has_live_target,
        self_state: resources.self_state,
        target: actors.target,
        nearby: actors.nearby,
        group: resources.group,
        pending_invite: resources.pending_invite,
        nav_hint: nav,
        events: events.drain().map_err(ObservationGap::Events)?,
        action_outcomes: std::mem::take(settled),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionHead, ActionOutcomeStage, AgentEvent, CampFilter, CombatRole, PostureKind,
        actors::tests::{admitted, npc},
    };
    use eq_client_core::{
        SpawnKind, WorldEvent, WorldUpdate, ZoningAnswer,
        combat::{Damage, DamageOutcome},
        control::{ControlAnswer, StunState},
        group::GroupUpdate,
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
        world::NoSpells,
    };

    struct Scene {
        world: ClientWorld,
        goals: GoalSource,
        evidence: ActorEvidence,
        events: EventRing,
        settled: Vec<ActionOutcome>,
        now: Instant,
    }

    impl Scene {
        fn new() -> Self {
            Self {
                world: admitted(),
                goals: GoalSource::new(GoalDirective::HoldCamp {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    radius: 10.0,
                    role: CombatRole::Solo,
                    filter: CampFilter::default(),
                }),
                evidence: ActorEvidence::new(1),
                events: EventRing::default(),
                settled: vec![],
                now: Instant::now(),
            }
        }

        fn game(&mut self, event: WorldEvent) {
            let update = WorldUpdate::Game(event);
            let changes = self.world.apply(&update, self.now, &NoSpells);
            self.events.record(
                &self.world,
                &update,
                &changes,
                Duration::ZERO,
                &mut self.evidence.victims,
            );
        }

        fn ready(&mut self) {
            self.game(WorldEvent::HealthPercent {
                spawn_id: 7,
                percent: 30,
            });
            self.game(WorldEvent::ControlAnswer(Admitted {
                session_id: 1,
                event: ControlAnswer::Stun {
                    revision: 0,
                    state: StunState::Clear,
                },
            }));
        }

        fn hit(&mut self, source_id: u16, target_id: u16) {
            self.game(WorldEvent::Damage(Damage {
                source_id,
                target_id,
                kind: 0,
                spell_id: None,
                outcome: DamageOutcome::Hit(9),
                push: None,
            }));
        }

        fn tick(&self) -> ObservationInput {
            ObservationInput {
                now: self.now,
                elapsed: Duration::from_millis(100),
                velocity: [0.0; 3],
                stuck: false,
                in_combat: false,
                assisted: None,
                water: None,
                nav_target: None,
                nav_hint: NavHintObs {
                    navmesh_ready: true,
                    target_reachable: None,
                    target_los: None,
                    clearance_rays: [50.0; 8],
                },
            }
        }

        fn frame(&mut self, tick: ObservationInput) -> Result<AgentObservation, ObservationGap> {
            observe(
                &self.world,
                &mut self.goals,
                &self.evidence,
                tick,
                |_| Some(2.0),
                &mut self.events,
                &mut self.settled,
            )
        }
    }

    #[test]
    fn zero_percent_preserves_the_attacker_until_the_death_message() {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::Spawns(vec![npc(8)]));
        scene.game(WorldEvent::TargetAnswer(Admitted {
            session_id: 1,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(8),
                    available: true,
                },
            },
        }));
        scene.hit(8, 7);
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 8,
            percent: 0,
        });
        for _ in 0..2 {
            let obs = scene.frame(scene.tick()).unwrap();
            let target = obs.target.unwrap();
            assert_eq!(target.hp_pct, Some(0));
            assert_eq!(target.posture, PostureKind::Standing);
            assert!(target.combat.is_hitting_me && target.combat.goal_authorized);
            assert!(obs.goal_has_live_target);
            assert!(matches!(obs.goal, GoalDirective::HoldCamp { .. }));
            assert!(
                scene
                    .evidence
                    .victims
                    .under_attack(&scene.world, Duration::ZERO)
            );
            scene.hit(8, 7);
        }
        scene.game(WorldEvent::Death(eq_client_core::Death {
            spawn_id: 8,
            killer_id: 7,
            corpse_id: 8,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }));
        assert!(
            !scene
                .evidence
                .victims
                .under_attack(&scene.world, Duration::ZERO)
        );
        let obs = scene.frame(scene.tick()).unwrap();
        assert!(obs.target.is_none() && !obs.goal_has_live_target);
        assert!(matches!(obs.goal, GoalDirective::Rest { .. }));
        let corpse = obs.nearby.iter().find(|a| a.spawn_id == 8).unwrap();
        assert_eq!(corpse.posture, PostureKind::Dead);
        assert!(!corpse.combat.is_hitting_me);
    }

    #[test]
    fn zero_percent_preserves_group_identity_and_follow_until_death() {
        let mut scene = Scene::new();
        scene.ready();
        let mut friend = npc(22);
        friend.kind = SpawnKind::Player;
        friend.name = "Rin".into();
        scene.game(WorldEvent::Spawns(vec![friend, npc(8)]));
        scene.game(WorldEvent::Group(GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        }));
        let key = (22, scene.world.spawn(22).unwrap().revision);
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 22,
            percent: 0,
        });
        scene.hit(8, 22);
        let obs = scene.frame(scene.tick()).unwrap();
        assert_eq!(obs.group[0].hp_pct, Some(0));
        assert!(crate::arbitrate::follow_position(&obs, key).is_some());
        assert!(
            obs.nearby
                .iter()
                .any(|a| a.combat.hitting_group_member == Some(22))
        );
        scene.game(WorldEvent::Death(eq_client_core::Death {
            spawn_id: 22,
            killer_id: 8,
            corpse_id: 22,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }));
        let obs = scene.frame(scene.tick()).unwrap();
        assert!(crate::arbitrate::follow_position(&obs, key).is_none());
        assert!(
            obs.nearby
                .iter()
                .all(|a| a.combat.hitting_group_member.is_none())
        );
    }

    #[test]
    fn a_melee_attacker_on_the_same_spot_remains_visible_to_the_policy() {
        for heading in [0., 117., 256., 511.] {
            let mut scene = Scene::new();
            scene.ready();
            let mut attacker = npc(8);
            attacker.position = scene.world.player().unwrap().position;
            attacker.position.x = -0.0;
            attacker.position.heading = heading;
            scene.game(WorldEvent::Spawns(vec![attacker]));
            scene.hit(8, 7);
            let obs = scene.frame(scene.tick()).unwrap();
            let actor = &obs.nearby[0];
            assert!(obs.goal_has_live_target && actor.combat.goal_authorized);
            assert!(actor.combat.is_hitting_me && actor.combat.in_melee_range);
            assert!(actor.distance.abs() < f32::EPSILON);
            assert_eq!(actor.rel_bearing.to_bits(), 0_f32.to_bits());
            assert_eq!(actor.target_facing_rel.to_bits(), 0_f32.to_bits());
            assert!(matches!(obs.goal, GoalDirective::HoldCamp { .. }));
            assert!(scene.frame(scene.tick()).is_ok());
        }
    }
    #[test]
    fn resources_and_geometry_must_be_current_before_consuming_deltas() {
        let mut scene = Scene::new();
        assert_eq!(
            scene.frame(scene.tick()),
            Err(ObservationGap::Resources(ResourceGap::Health))
        );
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 7,
            percent: 30,
        });
        assert_eq!(scene.frame(scene.tick()), Err(ObservationGap::Stun));
        scene.ready();
        scene.game(WorldEvent::Spawns(vec![npc(8)]));
        scene.hit(8, 7);
        scene.settled.push(ActionOutcome {
            origin_tick_id: 2,
            head: ActionHead::Ability,
            stage: ActionOutcomeStage::TimedOut,
        });
        let mut invalid = scene.tick();
        invalid.nav_hint.clearance_rays[0] = f32::NAN;
        assert_eq!(scene.frame(invalid), Err(ObservationGap::Navigation));
        let obs = scene.frame(scene.tick()).unwrap();
        assert_eq!(
            (obs.tick_ms, obs.admission_id, obs.self_state.hp_pct),
            (100, 1, 30)
        );
        assert!(obs.goal_has_live_target && obs.nearby[0].combat.is_hitting_me);
        assert!(matches!(
            obs.events.as_slice(),
            [AgentEvent::CombatHit { damage: 9, .. }]
        ));
        assert_eq!(obs.action_outcomes[0].origin_tick_id, 2);
        let next = scene.frame(scene.tick()).unwrap();
        assert!(next.events.is_empty() && next.action_outcomes.is_empty());
    }

    #[test]
    fn distant_attacker_displaces_a_bystander_and_interrupts_rest() {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::Spawns((8..=32).map(npc).collect()));
        assert!(matches!(
            scene.frame(scene.tick()).unwrap().goal,
            GoalDirective::Rest { .. }
        ));
        scene.hit(32, 7);
        let first = scene.frame(scene.tick()).unwrap();
        assert_eq!(first.events.len(), 1);
        assert_eq!(first.nearby.len(), 24);
        assert_eq!(first.nearby.last().unwrap().spawn_id, 32);
        assert!(first.nearby.last().unwrap().combat.is_hitting_me);
        assert!(matches!(
            scene.goals.active(),
            GoalDirective::HoldCamp { .. }
        ));
        scene.game(WorldEvent::TargetAnswer(Admitted {
            session_id: 1,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 42,
                    spawn_id: Some(32),
                    available: true,
                },
            },
        }));
        let mut tick = scene.tick();
        tick.nav_hint.target_los = Some(true);
        tick.nav_target = Some((32, 0));
        assert_eq!(scene.frame(tick), Err(ObservationGap::Navigation));
        let mut tick = scene.tick();
        tick.nav_hint.target_los = Some(true);
        tick.nav_target = Some((32, scene.world.spawn(32).unwrap().revision));
        let frame = scene.frame(tick).unwrap();
        assert!(frame.goal_has_live_target && frame.target.unwrap().combat.goal_authorized);
        assert!(frame.nearby.iter().any(|a| a.spawn_id == 32));
        assert_eq!(frame.events, [] as [AgentEvent; 0]);
    }

    #[test]
    fn a_held_group_attacker_stays_visible_without_blocking_rest_or_drawing_the_tank() {
        let mut scene = Scene::new();
        scene.ready();
        let mut member = npc(8);
        member.kind = SpawnKind::Player;
        member.name = "Rin".into();
        let mut far = npc(44);
        far.position.x = 80.;
        scene.game(WorldEvent::Spawns(vec![member, far]));
        scene.game(WorldEvent::Group(GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        }));
        scene.hit(44, 8);
        let key = (44, scene.world.spawn(44).unwrap().revision);
        scene.goals.hold = crate::PullHold::new(false, [key]);
        let tick = scene.tick();
        let attacked = |s: &Scene| {
            s.evidence
                .victims
                .group_attacked(&s.world, s.tick().elapsed, &s.goals.hold)
        };
        assert!(!attacked(&scene));
        let frame = scene.frame(tick).unwrap();
        let mob = frame.nearby.iter().find(|a| a.spawn_id == 44).unwrap();
        assert_eq!(mob.combat.hitting_group_member, Some(8));
        assert!(mob.attackable && !mob.combat.goal_authorized);
        assert!(!frame.goal_has_live_target);
        assert!(matches!(frame.goal, GoalDirective::Rest { .. }));
        assert_eq!(posture(frame, scene.now), Some(crate::PostureChoice::Sit));
        scene.game(WorldEvent::Posture {
            spawn_id: 7,
            posture: eq_client_core::PostureState::Sitting,
        });
        let seated = scene.frame(scene.tick()).unwrap();
        assert_eq!(posture(seated, scene.now), None);
        scene.hit(44, 7);
        assert!(attacked(&scene));
        let defense = scene.frame(scene.tick()).unwrap();
        assert!(defense.goal_has_live_target);
        assert_eq!(
            posture(defense, scene.now),
            Some(crate::PostureChoice::Stand)
        );
    }

    #[test]
    fn a_hurt_puller_never_sits_down_under_a_held_creatures_blows() {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::Spawns(vec![npc(44)]));
        let key = (44, scene.world.spawn(44).unwrap().revision);
        scene.goals.hold = crate::PullHold::new(true, [key]);
        scene.hit(44, 7);
        let frame = scene.frame(scene.tick()).unwrap();
        let mob = frame.nearby.iter().find(|a| a.spawn_id == 44).unwrap();
        assert!(mob.combat.is_hitting_me && !mob.combat.goal_authorized);
        let goal = format!("{:?}", frame.goal);
        assert_eq!(posture(frame, scene.now), None, "{goal}");
        assert!(goal.starts_with("HoldCamp"), "{goal}");
    }

    #[test]
    fn an_attacker_that_may_not_be_fought_still_prevents_sitting() {
        let mut scene = Scene::new();
        scene.ready();
        scene
            .goals
            .set_goal(GoalDirective::Rest { target_hp_pct: 95 });
        let mut merchant = npc(45);
        merchant.class = Some(41);
        scene.game(WorldEvent::Spawns(vec![merchant]));
        scene.hit(45, 7);
        let frame = scene.frame(scene.tick()).unwrap();
        let mob = frame.nearby.iter().find(|a| a.spawn_id == 45).unwrap();
        assert!(mob.combat.is_hitting_me && !mob.combat.goal_authorized);
        assert_eq!(posture(frame, scene.now), None);
    }

    #[test]
    fn a_held_runner_cannot_win_back_permission_beside_an_add() {
        let mut scene = moving_runner();
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 7,
            percent: 80,
        });
        scene.game(WorldEvent::Spawns(vec![npc(9)]));
        scene.hit(9, 7);
        let key = (8, scene.world.spawn(8).unwrap().revision);
        assert!(hunted_at(&mut scene, 16., 1));
        scene.goals.hold = crate::PullHold::new(false, [key]);
        let chase = chase_at(&mut scene, 13., 2);
        let runner = chase.nearby.iter().find(|a| a.spawn_id == 8).unwrap();
        assert!(runner.attackable && !runner.combat.goal_authorized);
        assert!(!scene.goals.chases.permits(runner));
        let intent = crate::HeuristicMeleePolicy::default().decide(&decision(chase));
        assert!(matches!(
            intent.combat.target,
            Some(crate::TargetAction::Select { spawn_id: 9, .. })
        ));
    }

    #[test]
    fn a_returning_puller_keeps_walking_when_the_tagged_creature_hits() {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::Spawns(vec![npc(8)]));
        scene.hit(8, 7);
        scene.goals.set_goal(GoalDirective::MoveTo {
            x: 80.,
            y: 0.,
            z: 0.,
            stop_radius: 5.,
        });
        let key = (8, scene.world.spawn(8).unwrap().revision);
        scene.goals.hold = crate::PullHold::new(true, [key]);
        let frame = scene.frame(scene.tick()).unwrap();
        let actor = &frame.nearby[0];
        assert!(actor.combat.is_hitting_me && actor.attackable);
        assert!(!actor.combat.goal_authorized && !frame.goal_has_live_target);
        let intent = crate::HeuristicMeleePolicy::default().decide(&decision(frame));
        assert!(matches!(
            intent.locomotion,
            crate::LocomotionIntent::NavigateTo { .. }
        ));
        scene.game(WorldEvent::Despawn(8));
        scene.game(WorldEvent::Spawns(vec![npc(8)]));
        scene.hit(8, 7);
        assert!(scene.frame(scene.tick()).unwrap().goal_has_live_target);
    }

    #[test]
    fn a_group_attacker_beyond_the_nearest_twenty_four_is_still_seen() {
        let mut scene = Scene::new();
        scene.ready();
        let mut member = npc(8);
        member.kind = SpawnKind::Player;
        member.name = "Rin".into();
        let mut attacker = npc(44);
        attacker.position.x = 35.7;
        let mut list = vec![member, attacker];
        for id in 9..=32 {
            let mut actor = npc(id);
            if id < 23 {
                actor.kind = SpawnKind::PlayerCorpse;
            }
            actor.position.x = if id < 23 { 8.6 } else { 30.7 };
            list.push(actor);
        }
        scene.game(WorldEvent::Spawns(list));
        scene.game(WorldEvent::Group(GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        }));
        scene.hit(44, 8);
        let frame = scene.frame(scene.tick()).unwrap();
        assert_eq!(frame.nearby.len(), 24);
        let distant = frame.nearby.last().unwrap();
        assert_eq!(distant.spawn_id, 44);
        assert_eq!(distant.combat.hitting_group_member, Some(8));
        assert!(
            frame
                .nearby
                .windows(2)
                .all(|p| p[0].distance <= p[1].distance)
        );
        assert_eq!(
            frame
                .nearby
                .iter()
                .filter(|a| a.kind == crate::ActorKind::PlayerCorpse)
                .count(),
            12
        );
        // Corpses alone must not account for the attacker keeping its slot.
        scene.game(WorldEvent::Spawns((45..=68).map(npc).collect()));
        let crowded = scene.frame(scene.tick()).unwrap();
        assert_eq!(crowded.nearby.last().unwrap().spawn_id, 44);
        assert!(
            crowded
                .nearby
                .iter()
                .all(|a| a.kind != crate::ActorKind::PlayerCorpse)
        );
    }

    #[test]
    fn twenty_five_complete_attackers_do_not_pause_the_agent() {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::Spawns((8..=32).map(npc).collect()));
        for id in 8..=32 {
            scene.hit(id, 7);
        }
        let frame = scene.frame(scene.tick()).unwrap();
        assert_eq!(
            frame.nearby.iter().map(|a| a.spawn_id).collect::<Vec<_>>(),
            (8..32).collect::<Vec<_>>()
        );
        assert!(frame.nearby.iter().all(|a| a.combat.is_hitting_me));
        assert_eq!(scene.goals.overflow, 1);
        assert!(matches!(frame.goal, GoalDirective::HoldCamp { .. }));
    }

    #[test]
    fn actor_and_group_bindings_agree_and_incomplete_facts_do_not_clear_a_goal() {
        let mut scene = Scene::new();
        scene.ready();
        let mut ally = npc(9);
        ally.name = "Rin".into();
        ally.kind = SpawnKind::Player;
        scene.game(WorldEvent::Group(GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        }));
        scene.game(WorldEvent::Spawns(vec![npc(8), ally]));
        let tick = scene.tick();
        assert_eq!(
            observe(
                &scene.world,
                &mut scene.goals,
                &scene.evidence,
                tick,
                |_| None,
                &mut scene.events,
                &mut scene.settled
            ),
            Err(ObservationGap::GoalTarget)
        );
        scene.hit(8, 9);
        let obs = scene.frame(scene.tick()).unwrap();
        assert!(matches!(obs.goal, GoalDirective::HoldCamp { .. }));
        assert_eq!(obs.group[0].revision, Some(obs.nearby[1].revision));
        assert_eq!(obs.nearby[0].combat.hitting_group_member, Some(9));
    }

    #[test]
    fn line_of_sight_and_path_queries_must_name_the_current_target_revision() {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::Spawns(vec![npc(8)]));
        scene.game(WorldEvent::TargetAnswer(Admitted {
            session_id: 1,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(8),
                    available: true,
                },
            },
        }));
        let revision = scene.world.spawn(8).unwrap().revision;
        for (los, reachable) in [(Some(true), None), (None, Some(false))] {
            let mut tick = scene.tick();
            tick.nav_target = Some((8, revision + 1));
            tick.nav_hint.target_los = los;
            tick.nav_hint.target_reachable = reachable;
            assert_eq!(scene.frame(tick), Err(ObservationGap::Navigation));
        }
        let mut tick = scene.tick();
        tick.nav_target = Some((8, revision));
        tick.nav_hint.target_los = Some(false);
        assert_eq!(scene.frame(tick).unwrap().nav_hint.target_los, Some(false));
    }

    #[test]
    fn confirmed_self_selection_needs_no_zone_spawn_but_a_pending_one_is_not_clear() {
        let mut scene = Scene::new();
        scene.ready();
        assert!(scene.world.spawn(7).is_none());
        let request_id = scene.world.next_target_request();
        scene.world.select_target(Some(7));
        assert_eq!(scene.frame(scene.tick()), Err(ObservationGap::Selection));
        scene.game(WorldEvent::TargetAnswer(Admitted {
            session_id: 1,
            event: TargetAnswer::Sent {
                request_id,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(7),
                    available: true,
                },
            },
        }));
        let obs = scene.frame(scene.tick()).unwrap();
        assert_eq!(obs.self_state.spawn_id, 7);
        assert!(obs.target.is_none());
        assert_eq!(scene.world.target_intent().unwrap().spawn_id, Some(7));
    }

    #[test]
    fn missing_radii_outside_the_goal_do_not_block_a_complete_candidate() {
        let mut scene = Scene::new();
        scene.ready();
        let mut distant = npc(9);
        distant.position.z = 12.0;
        let mut shop = npc(10);
        shop.class = Some(eq_client_core::services::MERCHANT_CLASS);
        let mut pet = npc(11);
        pet.pet_owner = Some(7);
        scene.game(WorldEvent::Spawns(vec![npc(8), distant, shop, pet]));
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 7,
            percent: 99,
        });
        let tick = scene.tick();
        let obs = observe(
            &scene.world,
            &mut scene.goals,
            &scene.evidence,
            tick,
            |s| (s.state.spawn_id == 8).then_some(2.0),
            &mut scene.events,
            &mut scene.settled,
        )
        .unwrap();
        assert!(!obs.goal_has_live_target);
        assert_eq!(obs.nearby.len(), 1);
        assert_eq!(obs.nearby[0].spawn_id, 8);
        let pin = GoalDirective::EngageTarget {
            spawn_id: 8,
            revision: scene.world.spawn(8).unwrap().revision,
            role: CombatRole::Solo,
        };
        let seen = scene
            .evidence
            .actors(&scene.world, (scene.now, Duration::ZERO), &pin, None, |s| {
                (s.state.spawn_id == 8).then_some(2.0)
            })
            .unwrap();
        assert_eq!(seen.goal_has_live_target, Some(false));
        let missing = scene
            .evidence
            .actors(
                &scene.world,
                (scene.now, Duration::ZERO),
                &pin,
                None,
                |_| None,
            )
            .unwrap();
        assert_eq!(missing.goal_has_live_target, None);
    }

    fn outside_camp() -> Scene {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 7,
            percent: 33,
        });
        scene.goals.set_goal(GoalDirective::HoldCamp {
            x: 12.,
            y: 0.,
            z: 0.,
            radius: 10.,
            role: CombatRole::Solo,
            filter: CampFilter::default(),
        });
        scene
    }

    fn posture(obs: AgentObservation, now: Instant) -> Option<crate::PostureChoice> {
        let mut decisions = crate::DecisionTracker::new(1, 1);
        decisions.arm();
        let step = decisions.step(now, 1, obs).unwrap();
        crate::HeuristicMeleePolicy::default()
            .decide(&step)
            .combat
            .posture
    }

    #[test]
    fn confirmed_hits_never_make_a_friend_merchant_or_player_pet_chaseable() {
        let mut scene = Scene::new();
        scene.ready();
        let mut merchant = npc(9);
        merchant.class = Some(eq_client_core::services::MERCHANT_CLASS);
        let mut pet = npc(10);
        pet.pet_owner = Some(7);
        scene.game(WorldEvent::Spawns(vec![npc(8), merchant, pet]));
        let reply = eq_network_game::combat::Consideration {
            target_id: 8,
            faction: 4,
            color: crate::ConColor::Blue,
            hit_points: None,
        };
        scene.game(WorldEvent::Consideration(reply));
        scene.evidence.considered(
            &scene.world,
            Some((1, 8, scene.world.spawn(8).unwrap().revision)),
            reply,
        );
        for id in 8..=10 {
            scene.game(WorldEvent::HealthPercent {
                spawn_id: id,
                percent: 10,
            });
            scene.hit(7, id);
            scene.hit(id, 7);
        }
        for seconds in [1, 6] {
            let frame = chase_at(&mut scene, 40., seconds);
            assert_eq!(frame.nearby.len(), 3);
            assert!(
                frame
                    .nearby
                    .iter()
                    .all(|a| !a.attackable && !a.combat.goal_authorized)
            );
            assert!(!frame.goal_has_live_target);
        }
    }

    fn before_contact() -> Scene {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 7,
            percent: 100,
        });
        let mut friend = npc(22);
        friend.kind = SpawnKind::Player;
        friend.name = "Rin".into();
        scene.game(WorldEvent::Spawns(vec![npc(8), npc(9), friend]));
        scene.game(WorldEvent::Group(GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        }));
        for id in [8, 9] {
            let reply = eq_network_game::combat::Consideration {
                target_id: id,
                faction: 7,
                color: crate::ConColor::Blue,
                hit_points: None,
            };
            scene.game(WorldEvent::Consideration(reply));
            scene.evidence.considered(
                &scene.world,
                Some((1, id, scene.world.spawn(id).unwrap().revision)),
                reply,
            );
        }
        scene.game(WorldEvent::TargetAnswer(Admitted {
            session_id: 1,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(8),
                    available: true,
                },
            },
        }));
        let first = scene.frame(scene.tick()).unwrap().target.unwrap();
        assert!(first.combat.goal_authorized && first.combat.in_melee_range);
        scene
    }

    fn decision(obs: AgentObservation) -> crate::AgentStepInput {
        crate::AgentStepInput {
            agent_id: 1,
            session_id: 1,
            control_epoch: 1,
            episode_id: 1,
            tick_id: 1,
            episode_reset: true,
            recurrent_reset: true,
            prev_tick_fallback: false,
            obs,
        }
    }

    fn attempt(scene: &mut Scene, seconds: u64, active_ms: u64) -> AgentObservation {
        if active_ms > 0 {
            let key = (8, scene.world.spawn(8).unwrap().revision);
            scene
                .goals
                .chases
                .walk(key, Duration::from_millis(active_ms), None);
        }
        let mut tick = scene.tick();
        tick.elapsed = Duration::from_secs(seconds);
        scene.frame(tick).unwrap()
    }

    fn authorized(scene: &mut Scene, seconds: u64, active_ms: u64) -> bool {
        let obs = attempt(scene, seconds, active_ms);
        obs.target.unwrap().combat.goal_authorized
    }

    #[test]
    fn a_wall_inside_melee_range_costs_ten_walking_seconds_then_allows_a_retry() {
        let mut scene = before_contact();
        assert!(authorized(&mut scene, 10, 9999));
        assert!(authorized(&mut scene, 40, 0));
        let obs = attempt(&mut scene, 41, 1);
        assert!(!obs.target.as_ref().unwrap().combat.goal_authorized);
        assert!(
            !obs.nearby
                .iter()
                .find(|a| a.spawn_id == 8)
                .unwrap()
                .combat
                .goal_authorized
        );
        let next = crate::HeuristicMeleePolicy::default().decide(&decision(obs));
        assert!(matches!(
            next.combat.target,
            Some(crate::TargetAction::Select { spawn_id: 9, .. })
        ));
        assert!(!authorized(&mut scene, 100, 0));
        assert!(authorized(&mut scene, 101, 0));
    }

    #[test]
    fn a_swing_at_a_group_member_cancels_exclusion_and_a_hit_prevents_it() {
        let mut scene = before_contact();
        assert!(!authorized(&mut scene, 10, 10000));
        let revision = |id| scene.world.spawn(id).unwrap().revision;
        scene.evidence.victims.record(
            1,
            (8, revision(8)),
            Some((22, revision(22))),
            Duration::from_secs(11),
        );
        let actor = attempt(&mut scene, 11, 0).target.unwrap();
        assert_eq!(actor.combat.hitting_group_member, Some(22));
        assert!(actor.combat.goal_authorized);
        assert!(authorized(&mut scene, 17, 0));

        let mut scene = before_contact();
        scene.hit(7, 8);
        assert!(authorized(&mut scene, 9, 10000));
        // An old hit buys no endless walk against a wall.
        assert!(authorized(&mut scene, 11, 0));
        assert!(authorized(&mut scene, 12, 9999));
        assert!(!authorized(&mut scene, 13, 1));
    }

    fn hunted_at(scene: &mut Scene, distance: f32, seconds: u64) -> bool {
        let frame = chase_at(scene, distance, seconds);
        let runner = frame.nearby.iter().find(|a| a.spawn_id == 8).unwrap();
        runner.combat.goal_authorized
    }

    fn former_opponent() -> Scene {
        let mut scene = before_contact();
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 8,
            percent: 25,
        });
        scene.hit(7, 8);
        scene
    }

    fn moving_runner() -> Scene {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::Spawns(vec![npc(8)]));
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 8,
            percent: 25,
        });
        scene.hit(7, 8);
        scene
    }

    #[test]
    fn carried_distance_decides_the_last_nearby_slot_and_matches_the_roster() {
        let mut scene = Scene::new();
        scene.ready();
        let mut friend = npc(8);
        friend.name = "Rin".into();
        friend.kind = SpawnKind::Player;
        friend.forward = 0.5;
        let mut list: Vec<_> = (9..=32).map(npc).collect();
        list[23].position.x = 15.;
        list.push(friend);
        scene.game(WorldEvent::Spawns(list));
        scene.game(WorldEvent::Group(GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        }));
        let mut tick = scene.tick();
        tick.now += Duration::from_millis(500);
        let early = scene.frame(tick).unwrap();
        let member = early.nearby.last().unwrap();
        assert_eq!(member.spawn_id, 8);
        assert!(member.pos[1] > 5.);
        assert_eq!(early.group[0].pos, Some(member.pos));
        assert_eq!(early.group[0].distance, Some(member.distance));
        let mut tick = scene.tick();
        tick.now += Duration::from_secs(2);
        let later = scene.frame(tick).unwrap();
        assert_eq!(later.nearby.last().unwrap().spawn_id, 32);
        assert!(later.nearby.iter().all(|actor| actor.spawn_id != 8));
    }

    #[test]
    fn ticking_the_world_preserves_the_full_walker_observation() {
        let walking = || {
            let mut scene = moving_runner();
            let mut position = scene.world.spawn(8).unwrap().state.position;
            position.heading = 128.;
            scene.game(WorldEvent::Position {
                spawn_id: 8,
                position,
                velocity: [0.; 3],
                forward: 0.5,
                turn: 0.,
            });
            scene
        };
        let mut direct = walking();
        let mut cached = walking();
        let mut last = cached.world.spawn(8).unwrap().state.position.x;
        for ms in [3, 49, 50, 51, 78, 151, 377, 1_201, 5_023] {
            let elapsed = Duration::from_millis(ms);
            cached.world.tick_spawns(cached.now + elapsed);
            let sample = |scene: &mut Scene| {
                let mut tick = scene.tick();
                tick.now += elapsed;
                tick.elapsed = elapsed;
                scene.frame(tick).unwrap()
            };
            let expected = sample(&mut direct);
            let position = cached.world.spawn(8).unwrap().state.position;
            assert!(position.x > last, "lost the remainder at {ms} ms");
            last = position.x;
            assert_eq!([position.x, position.y, position.z], expected.nearby[0].pos);
            assert_eq!(sample(&mut cached), expected, "{ms} ms");
        }
    }

    #[test]
    fn a_walker_moves_between_reports_until_a_stop() {
        let mut scene = moving_runner();
        let mut position = scene.world.spawn(8).unwrap().state.position;
        position.heading = 128.;
        position.x = -6.;
        let report = |forward| WorldEvent::Position {
            spawn_id: 8,
            position,
            velocity: [0.; 3],
            forward,
            turn: 0.,
        };
        scene.game(report(0.5));
        let start = scene.now;
        let mut previous = position.x;
        for seconds in [1_u16, 3, 5] {
            let mut tick = scene.tick();
            tick.elapsed = Duration::from_secs(seconds.into());
            tick.now = start + tick.elapsed;
            let frame = scene.frame(tick).unwrap();
            let actor = &frame.nearby[0];
            let expected = position.x + 11.636 * f32::from(seconds);
            assert!(
                (actor.pos[0] - expected).abs() < 0.5,
                "{seconds} {:?}",
                actor.pos
            );
            assert!(actor.pos[0] > previous);
            previous = actor.pos[0];
            assert!(actor.vel[0] > 11.);
            assert!(actor.rel_bearing < -1.5 && actor.target_facing_rel.abs() > 3.);
            assert!(crate::goal::fleeing(actor, frame.self_state.pos));
            assert_eq!(actor.combat.in_melee_range, seconds == 1);
            let [x, y, z] = frame.self_state.pos;
            assert!(
                (actor.distance - (previous - x).hypot(actor.pos[1] - y).hypot(position.z - z))
                    .abs()
                    < 0.001
            );
        }
        scene.now += Duration::from_secs(6);
        scene.game(report(0.));
        let mut tick = scene.tick();
        tick.now += Duration::from_secs(3);
        tick.elapsed = Duration::from_secs(9);
        let frame = scene.frame(tick).unwrap();
        assert_eq!(frame.nearby[0].pos, [position.x, position.y, position.z]);
        assert_eq!(frame.nearby[0].vel, [0.; 3]);
    }

    #[test]
    fn a_forward_only_report_reaches_the_model_and_the_chase_rule() {
        for (heading, x, y) in [
            (384., -1., 0.),
            (0., 0., 1.),
            (128., 1., 0.),
            (256., 0., -1.),
        ] {
            let mut scene = moving_runner();
            let mut position = scene.world.spawn(8).unwrap().state.position;
            position.x = x * 40.;
            position.y = y * 40.;
            position.heading = heading;
            let report = |forward| WorldEvent::Position {
                spawn_id: 8,
                position,
                velocity: [0.; 3],
                forward,
                turn: 0.,
            };
            scene.game(report(0.5));
            let mut tick = scene.tick();
            tick.elapsed = Duration::from_secs(5);
            let frame = scene.frame(tick).unwrap();
            let actor = &frame.nearby[0];
            assert_eq!(actor.pos, [position.x, position.y, position.z]);
            for (actual, expected) in actor.vel.into_iter().zip([11.636 * x, 11.636 * y, 0.]) {
                assert!((actual - expected).abs() < 0.01, "{:?}", actor.vel);
            }
            assert!(crate::goal::fleeing(actor, frame.self_state.pos));
            // Flight seen at five seconds extends pursuit beyond the
            // ordinary ten-second window since our only hit.
            let mut tick = scene.tick();
            tick.elapsed = Duration::from_secs(11);
            assert!(scene.frame(tick).unwrap().goal_has_live_target);
            scene.game(report(0.));
            let mut tick = scene.tick();
            tick.elapsed = Duration::from_secs(12);
            let frame = scene.frame(tick).unwrap();
            let stopped = &frame.nearby[0];
            assert!(stopped.vel.into_iter().all(|v| v == 0.));
            assert!(!crate::goal::fleeing(stopped, frame.self_state.pos));
        }
    }

    fn chase_at(scene: &mut Scene, distance: f32, seconds: u64) -> AgentObservation {
        let mut position = scene.world.spawn(8).unwrap().state.position;
        position.x = -distance;
        scene.game(WorldEvent::Position {
            spawn_id: 8,
            position,
            velocity: [-3., 0., 0.],
            forward: 0.,
            turn: 0.,
        });
        let mut tick = scene.tick();
        tick.elapsed = Duration::from_secs(seconds);
        scene.frame(tick).unwrap()
    }

    // Use a straight line from the anchor. The fighter and its opponent
    // have separate distances from camp, as in the recorded encounters.
    fn at_camp_limit(own_hp: u8, enemy_hp: u8) -> Scene {
        let mut scene = moving_runner();
        scene.goals.set_goal(GoalDirective::HoldCamp {
            x: 0.,
            y: 0.,
            z: 0.,
            radius: 50.,
            role: CombatRole::Solo,
            filter: CampFilter::default(),
        });
        for (spawn_id, percent) in [(7, own_hp), (8, enemy_hp)] {
            scene.game(WorldEvent::HealthPercent { spawn_id, percent });
        }
        scene.game(WorldEvent::TargetAnswer(Admitted {
            session_id: 1,
            event: TargetAnswer::Changed {
                request_id: 0,
                state: TargetState {
                    revision: 1,
                    spawn_id: Some(8),
                    available: true,
                },
            },
        }));
        scene
    }

    fn fighter_at(scene: &mut Scene, distance: f32) {
        scene.game(WorldEvent::MotionAnswer(Admitted {
            session_id: 1,
            event: eq_client_core::movement::MotionAnswer::Sent {
                created: scene.now,
                position: eq_client_core::WorldPosition {
                    x: -distance,
                    heading: 100.,
                    ..Default::default()
                },
                refused: None,
            },
        }));
    }

    fn strikes_in_place(scene: &Scene, frame: AgentObservation) {
        let runner = frame.target.as_ref().unwrap();
        assert!(runner.combat.in_melee_range && runner.combat.goal_authorized);
        assert!(frame.goal_has_live_target);
        assert!(matches!(frame.goal, GoalDirective::HoldCamp { .. }));
        let mut intent = crate::HeuristicMeleePolicy::default().decide(&decision(frame));
        assert_eq!(intent.combat.auto_attack, Some(true));
        scene.goals.chases.constrain(&mut intent.locomotion);
        let crate::LocomotionIntent::FaceHeading(heading) = intent.locomotion else {
            panic!("must face the opponent without closing the gap");
        };
        assert!((heading - 384.).abs() < 0.001);
    }

    #[test]
    fn finish_in_reach_beyond_the_start_and_breakoff_limits() {
        // TRF2 slot 3, ticks 1750, 2824 and 3177. The first distance
        // was rounded to 200 in the report. Put it just beyond the edge.
        for (own, hp, distance, gap, pursuing) in [
            (47, 6, 200.1, 9.1, true),
            (58, 18, 173., 7.8, false),
            (58, 21, 189., 10., false),
        ] {
            let mut scene = at_camp_limit(own, hp);
            if pursuing {
                fighter_at(&mut scene, 160.);
                assert!(chase_at(&mut scene, 169., 1).goal_has_live_target);
            }
            fighter_at(&mut scene, distance - gap);
            let frame = chase_at(&mut scene, distance, 2);
            strikes_in_place(&scene, frame);
            assert!(!chase_at(&mut scene, distance + 10., 3).goal_has_live_target);
        }
    }

    #[test]
    fn a_slow_runner_cannot_draw_the_fighter_into_the_extra_thirty_units() {
        let mut scene = at_camp_limit(60, 15);
        fighter_at(&mut scene, 165.);
        for second in 1..=5_u16 {
            let frame = chase_at(&mut scene, 171. + f32::from(second), second.into());
            strikes_in_place(&scene, frame);
        }
        let gone = chase_at(&mut scene, 179., 6);
        assert!(!gone.target.unwrap().combat.in_melee_range);
        assert!(!gone.goal_has_live_target);
    }

    #[test]
    fn a_runner_that_got_away_and_comes_back_into_camp_is_walked_to_again() {
        let mut scene = at_camp_limit(60, 15);
        let reply = eq_network_game::combat::Consideration {
            target_id: 8,
            faction: 7,
            color: crate::ConColor::Blue,
            hit_points: None,
        };
        scene.game(WorldEvent::Consideration(reply));
        scene.evidence.considered(
            &scene.world,
            Some((1, 8, scene.world.spawn(8).unwrap().revision)),
            reply,
        );
        fighter_at(&mut scene, 170.);
        let frame = chase_at(&mut scene, 178., 1);
        strikes_in_place(&scene, frame);
        assert!(!chase_at(&mut scene, 188., 2).goal_has_live_target);
        // It stops inside the circle within ten seconds of the last blow.
        fighter_at(&mut scene, 60.);
        let mut position = scene.world.spawn(8).unwrap().state.position;
        position.x = -30.;
        scene.game(WorldEvent::Position {
            spawn_id: 8,
            position,
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        });
        let mut tick = scene.tick();
        tick.elapsed = Duration::from_secs(8);
        let frame = scene.frame(tick).unwrap();
        assert!(frame.goal_has_live_target);
        let mut intent = crate::HeuristicMeleePolicy::default().decide(&decision(frame));
        scene.goals.chases.constrain(&mut intent.locomotion);
        assert!(matches!(
            intent.locomotion,
            crate::LocomotionIntent::StickTarget { spawn_id: 8, .. }
        ));
    }

    #[test]
    fn finishing_outside_camp_still_requires_contact_and_safe_health() {
        for (health, contact, allowed) in [
            (19, true, false),
            (20, true, true),
            (39, true, true),
            (60, false, false),
        ] {
            let mut scene = at_camp_limit(health, 15);
            if !contact {
                scene.evidence = ActorEvidence::new(1);
            }
            fighter_at(&mut scene, 180.);
            scene.game(WorldEvent::Spawns(vec![npc(9)]));
            scene.hit(9, 7);
            let frame = chase_at(&mut scene, 188., 2);
            assert_eq!(frame.target.unwrap().combat.goal_authorized, allowed);
        }
    }

    fn water_at(top: f32) -> eq_client_movement::driver::SwimCheck {
        use eq_client_movement::fixtures::{Pool, client, solid_box};
        let floor = solid_box([-30., -21., -30.].into(), [30., -20., 30.].into());
        eq_client_movement::driver::SwimCheck {
            client: client(),
            height: 10.,
            collision: eq_client_core::movement::CollisionWorld::new(floor)
                .unwrap()
                .with_liquids(Pool {
                    top,
                    liquid: eq_client_core::movement::Liquid::Water,
                }),
        }
    }

    #[test]
    fn in_water_keep_defending_self_and_group() {
        for victim in [7, 22] {
            let mut scene = before_contact();
            scene.hit(8, victim);
            let mut tick = scene.tick();
            tick.water = Some(water_at(10.));
            let frame = scene.frame(tick).unwrap();
            let actor = frame.target.as_ref().unwrap();
            assert!(actor.combat.is_hitting_me || actor.combat.hitting_group_member == Some(22));
            strikes_in_place(&scene, frame);
        }
    }

    #[test]
    fn in_water_a_wading_target_is_still_available() {
        for (level, height, allowed) in [(0.1, 10., true), (0.1, 6., false), (10., 10., false)] {
            let mut scene = before_contact();
            let mut tick = scene.tick();
            tick.water = Some(eq_client_movement::driver::SwimCheck {
                height,
                ..water_at(level)
            });
            assert_eq!(
                scene
                    .frame(tick)
                    .unwrap()
                    .target
                    .unwrap()
                    .combat
                    .goal_authorized,
                allowed
            );
        }
    }

    #[test]
    fn water_ends_the_pursuit_until_fresh_contact() {
        let mut scene = moving_runner();
        assert!(chase_at(&mut scene, 30., 1).goal_has_live_target);
        let mut tick = scene.tick();
        tick.elapsed = Duration::from_secs(2);
        tick.water = Some(water_at(10.));
        let wet = scene.frame(tick).unwrap();
        assert!(!wet.goal_has_live_target);
        assert!(!chase_at(&mut scene, 28., 3).goal_has_live_target);
    }

    #[test]
    fn the_chase_band_neither_starts_nor_breaks_a_chase() {
        // Camp radius is ten. A fresh opponent at +135 is too far away.
        let mut outside = moving_runner();
        let frame = chase_at(&mut outside, 145., 1);
        assert!(!frame.goal_has_live_target);
        assert_eq!(posture(frame, outside.now), Some(crate::PostureChoice::Sit));

        let mut scene = moving_runner();
        for (seconds, distance) in [(1, 130.), (2, 145.), (3, 160.)] {
            let frame = chase_at(&mut scene, distance, seconds);
            assert!(frame.nearby[0].combat.goal_authorized);
            assert!(matches!(frame.goal, GoalDirective::HoldCamp { .. }));
        }
        for (seconds, distance) in [(4, 161.), (5, 145.), (6, 90.)] {
            let frame = chase_at(&mut scene, distance, seconds);
            assert!(!frame.nearby[0].combat.goal_authorized);
            assert_eq!(posture(frame, scene.now), Some(crate::PostureChoice::Sit));
        }
        scene.evidence.victims.record(
            1,
            (8, scene.world.spawn(8).unwrap().revision),
            Some((7, 1)),
            Duration::from_secs(7),
        );
        assert!(chase_at(&mut scene, 90., 7).goal_has_live_target);
    }

    #[test]
    fn progress_extends_the_chase_but_danger_or_a_new_spawn_ends_it() {
        let mut scene = moving_runner();
        assert!(chase_at(&mut scene, 90., 1).goal_has_live_target);
        assert!(chase_at(&mut scene, 70., 9).goal_has_live_target);
        assert!(chase_at(&mut scene, 70., 18).goal_has_live_target);
        assert!(!chase_at(&mut scene, 70., 19).goal_has_live_target);

        for reason in 0..3 {
            let mut scene = moving_runner();
            scene.game(WorldEvent::HealthPercent {
                spawn_id: 7,
                percent: 20,
            });
            assert!(chase_at(&mut scene, 40., 1).goal_has_live_target);
            match reason {
                0 => scene.game(WorldEvent::HealthPercent {
                    spawn_id: 7,
                    percent: 19,
                }),
                1 => {
                    scene.game(WorldEvent::Spawns(vec![npc(9)]));
                    scene.hit(9, 7);
                }
                _ => scene.game(WorldEvent::Spawns(vec![npc(8)])),
            }
            let frame = chase_at(&mut scene, 40., 2);
            assert!(
                !frame
                    .nearby
                    .iter()
                    .find(|a| a.spawn_id == 8)
                    .unwrap()
                    .combat
                    .goal_authorized
            );
        }
    }

    #[test]
    fn a_near_runner_is_finished_while_another_opponent_attacks() {
        // Own health, distance of the runner, still allowed.
        for (health, distance, finished) in [
            (40, 13., true),
            (40, 30., true),
            (40, 31., false),
            (39, 13., false),
            (39, 3., true),
            (20, 3., true),
            (19, 3., false),
        ] {
            let mut scene = moving_runner();
            scene.game(WorldEvent::HealthPercent {
                spawn_id: 7,
                percent: health,
            });
            scene.game(WorldEvent::Spawns(vec![npc(9)]));
            scene.hit(9, 7);
            let frame = chase_at(&mut scene, distance, 2);
            let runner = frame.nearby.iter().find(|a| a.spawn_id == 8).unwrap();
            assert_eq!(
                runner.combat.goal_authorized, finished,
                "{health}% at {distance}"
            );
            assert!(crate::goal::fleeing(runner, frame.self_state.pos));
            let intent = crate::HeuristicMeleePolicy::default().decide(&decision(frame));
            let Some(crate::TargetAction::Select { spawn_id, .. }) = intent.combat.target else {
                panic!("{:?}", intent.combat);
            };
            assert_eq!(spawn_id, if finished { 8 } else { 9 }, "{health}%");
        }
    }

    #[test]
    fn a_former_opponent_can_be_finished_when_it_runs_through_the_camp() {
        // Lost over the limit, or given up for our own health.
        for (health, far) in [(50, 170.), (19, 13.)] {
            let mut scene = former_opponent();
            let own = |scene: &mut Scene, percent| {
                scene.game(WorldEvent::HealthPercent {
                    spawn_id: 7,
                    percent,
                });
            };
            assert!(hunted_at(&mut scene, 13., 1));
            own(&mut scene, health);
            assert!(!hunted_at(&mut scene, far, 2));
            own(&mut scene, 95);
            assert!(!hunted_at(&mut scene, 8., 9));
            assert!(hunted_at(&mut scene, 8., 10));
            // The circle ends at ten units. Without a new hit so does the fight.
            assert!(!hunted_at(&mut scene, 13., 11));
            own(&mut scene, 19);
            assert!(!hunted_at(&mut scene, 8., 12));
        }
        let mut stranger = before_contact();
        stranger.game(WorldEvent::HealthPercent {
            spawn_id: 8,
            percent: 25,
        });
        assert!(!hunted_at(&mut stranger, 8., 10));
    }

    #[test]
    fn a_stalled_chase_leaves_the_runner_alone_for_a_minute() {
        let mut scene = former_opponent();
        for (seconds, allowed) in [(1, true), (10, true), (11, false), (12, false), (70, false)] {
            assert_eq!(hunted_at(&mut scene, 8., seconds), allowed, "{seconds} s");
        }
        assert!(hunted_at(&mut scene, 8., 71));
    }

    #[test]
    fn closing_in_after_the_runner_got_a_head_start_is_progress() {
        let mut scene = moving_runner();
        scene.hit(8, 7);
        // The last swing hides the flight for five seconds. By then the
        // runner is far ahead, and the pursuer gains on it from there.
        for (seconds, distance) in [(1, 14.), (3, 25.), (5, 36.), (8, 30.), (11, 24.), (14, 18.)] {
            let frame = chase_at(&mut scene, distance, seconds);
            assert!(frame.goal_has_live_target, "{distance} after {seconds} s");
        }
        for (seconds, going) in [(23, true), (24, false)] {
            let frame = chase_at(&mut scene, 18., seconds);
            assert_eq!(frame.goal_has_live_target, going, "after {seconds} s");
        }
    }

    #[test]
    fn assist_chase_uses_the_bound_members_position_and_victim_evidence() {
        let mut scene = Scene::new();
        scene.ready();
        let mut friend = npc(22);
        friend.kind = SpawnKind::Player;
        friend.name = "Rin".into();
        friend.position.x = -40.;
        scene.game(WorldEvent::Spawns(vec![friend, npc(8)]));
        scene.game(WorldEvent::Group(GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        }));
        scene.goals.set_goal(GoalDirective::AssistMember {
            member_spawn_id: 22,
            member_revision: scene.world.spawn(22).unwrap().revision,
            role: CombatRole::MeleeDps,
        });
        scene.game(WorldEvent::HealthPercent {
            spawn_id: 8,
            percent: 10,
        });
        scene.hit(8, 22);
        assert!(chase_at(&mut scene, 155., 5).goal_has_live_target);
        assert!(chase_at(&mut scene, 185., 6).goal_has_live_target);
        assert!(!chase_at(&mut scene, 191., 7).goal_has_live_target);
    }

    #[test]
    fn a_runner_outside_camp_blocks_rest_until_the_chase_stalls() {
        // An attacker counts as fighting for five seconds after its last
        // swing, so its flight starts later than after a hit of our own.
        for (from, to, end) in [(7, 8, 10), (8, 7, 15)] {
            let mut scene = Scene::new();
            scene.ready();
            let mut runner = npc(8);
            runner.position.x = -40.;
            runner.velocity = [-3., 0., 0.];
            scene.game(WorldEvent::Spawns(vec![runner]));
            scene.game(WorldEvent::HealthPercent {
                spawn_id: 8,
                percent: 10,
            });
            scene.hit(from, to);
            for seconds in [0, 5, 9, 10, 14, 15, 16] {
                let mut tick = scene.tick();
                tick.elapsed = Duration::from_secs(seconds);
                let obs = scene.frame(tick).unwrap();
                assert_eq!(
                    obs.nearby[0].combat.goal_authorized,
                    seconds < end,
                    "{from} at {seconds}"
                );
                assert_eq!(
                    matches!(obs.goal, GoalDirective::Rest { .. }),
                    seconds >= end
                );
            }
        }
    }

    #[test]
    fn an_unresolved_swing_interrupts_rest_without_authorizing_a_new_target() {
        let mut scene = outside_camp();
        let quiet = scene.frame(scene.tick()).unwrap();
        assert_eq!(posture(quiet, scene.now), Some(crate::PostureChoice::Sit));
        scene.hit(8, 7);
        let hit = scene.frame(scene.tick()).unwrap();
        assert!(matches!(
            hit.events.as_slice(),
            [AgentEvent::CombatHit {
                attacker_id: None,
                defender_id: Some(7),
                is_melee: true,
                ..
            }]
        ));
        assert_eq!(posture(hit, scene.now), None);
        scene.game(WorldEvent::Spawns(vec![npc(8)]));
        let mut tick = scene.tick();
        tick.elapsed = Duration::from_millis(4_999);
        let later = scene.frame(tick).unwrap();
        assert!(!later.nearby[0].combat.is_hitting_me && !later.nearby[0].attackable);
        assert!(matches!(later.goal, GoalDirective::HoldCamp { .. }));
        let mut tick = scene.tick();
        tick.elapsed = Duration::from_secs(5);
        assert_eq!(
            posture(scene.frame(tick).unwrap(), scene.now),
            Some(crate::PostureChoice::Sit)
        );
    }

    #[test]
    fn incoming_ranged_damage_blocks_rest_outside_camp_without_melee_aggro() {
        let mut scene = outside_camp();
        scene.game(WorldEvent::Spawns(vec![npc(8)]));
        scene.game(WorldEvent::Damage(Damage {
            source_id: 8,
            target_id: 7,
            kind: 7,
            spell_id: None,
            outcome: DamageOutcome::Hit(5),
            push: None,
        }));
        let hit = scene.frame(scene.tick()).unwrap();
        assert!(!hit.nearby[0].combat.is_hitting_me && !hit.nearby[0].attackable);
        assert_eq!(posture(hit, scene.now), None);
    }

    #[test]
    fn terminal_observation_keeps_self_death_without_a_gameplay_target() {
        let mut scene = Scene::new();
        scene.ready();
        scene.game(WorldEvent::ZoningAnswer(Admitted {
            session_id: 1,
            event: ZoningAnswer::DeathBind,
        }));
        let obs = scene.frame(scene.tick()).unwrap();
        assert_eq!(obs.events, [AgentEvent::SelfDied]);
        assert_eq!(obs.self_state.posture, PostureKind::Dead);
        assert!(!obs.goal_has_live_target && obs.target.is_none());
    }
}
