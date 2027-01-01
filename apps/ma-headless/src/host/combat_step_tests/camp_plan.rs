use super::*;
use crate::run::camp::{Phase, Plan};
use eq_client_agent::{CombatRole, GoalDirective, HeuristicMeleePolicy, PostureChoice};

#[path = "meditate.rs"]
mod meditate;
#[path = "pull.rs"]
mod pull;

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/camp.json");

fn planned() -> Args {
    args(&[
        "--sessions",
        "3",
        "--group",
        "--policy",
        "ipc://127.0.0.1:5000",
        "--eq-dir",
        "fixture",
        "--camp-plan",
        FILE,
        "--camp-exclude-name",
        "a_friend",
        "--rest-until",
        "85",
    ])
}

#[test]
fn camp_plan_requires_one_managed_group_and_owns_its_goals() {
    let base = [
        "test",
        "--policy",
        "heuristic",
        "--eq-dir",
        "fixture",
        "--camp-plan",
        FILE,
    ];
    for flags in [
        &[][..],
        &["--group-leader", "Leader"],
        &["--group", "--goal", "idle"],
        &["--group", "--session-goal", "2=idle"],
    ] {
        assert!(
            Args::try_parse_from([&base[..], flags].concat()).is_err(),
            "{flags:?}"
        );
    }
    let mut args = planned();
    args.sessions = 2;
    assert!(matches!(
        args.clients(group::roster_field),
        Err("camp plan needs one role per session in slot order")
    ));
}

fn party() -> (Plan, Vec<Rig>) {
    party_at(0., 0.)
}

fn party_at(x: f32, y: f32) -> (Plan, Vec<Rig>) {
    let args = planned();
    let rigs = args
        .clients(group::roster_field)
        .unwrap()
        .into_iter()
        .map(|launch| {
            let mut rig = Rig::for_slot(launch.slot, launch.options, 32);
            rig.host.group = launch.group;
            admit_fight(&mut rig, 4, |me, enemy| {
                me.position.x = x;
                me.position.y = y;
                enemy.position.x = x;
                enemy.position.y += y;
            });
            rig
        })
        .collect();
    (args.camp_plan.unwrap(), rigs)
}

#[test]
fn camp_plan_binds_each_role_once_after_setup_without_takeover() {
    let (plan, mut rigs) = party();
    let now = rigs.last().unwrap().now;
    let setup = plan.coordinate(rigs.iter().map(|r| &r.host), now).unwrap();
    for rig in &mut rigs {
        assert_eq!(setup.change(rig.host.slot), None);
        rig.host.start_group_run(now, &mut rig.output);
    }
    let orders = plan
        .coordinate(rigs.iter().rev().map(|r| &r.host), now)
        .unwrap();
    for rig in &mut rigs {
        assert_eq!(orders.change(rig.host.slot), Some(Phase::Hold));
        rig.host
            .prepare_ordered(None, now, &mut rig.output, false, Some(&orders));
        let agent = rig.host.controller.as_ref().unwrap();
        assert!(agent.armed());
        let role = if rig.host.slot == 2 {
            CombatRole::MainTank
        } else {
            CombatRole::MeleeDps
        };
        assert_eq!(
            agent.goal(),
            &GoalDirective::HoldCamp {
                x: 1.,
                y: 2.,
                z: 4.,
                radius: 30.,
                role,
                filter: eq_client_agent::CampFilter {
                    excluded_names: vec!["a_friend".into()],
                    ..Default::default()
                },
            }
        );
    }
    let next = plan.coordinate(rigs.iter().map(|r| &r.host), now).unwrap();
    assert!((1..=3).all(|slot| next.change(slot).is_none()));
}

#[test]
fn only_the_member_in_another_zone_logs_out() {
    use crate::{run::prepare_frame, session::Session};
    let (_, mut rigs) = party();
    let now = rigs.last().unwrap().now;
    for rig in &mut rigs {
        rig.host.start_group_run(now, &mut rig.output);
    }
    let rig = rigs.last_mut().unwrap();
    rig.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
    let mut event = entered(8);
    if let ClientEvent::World(WorldEvent::Entered { zone, zone_id, .. }) = &mut event {
        *zone = "qeynos".into();
        *zone_id = 1;
    }
    rig.receive(event);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    let (mut sessions, _queues): (Vec<_>, Vec<_>) = rigs
        .into_iter()
        .map(|rig| (Session::offline(rig.host), rig.sent))
        .unzip();
    assert_eq!(
        prepare_frame(
            &mut sessions,
            &planned(),
            &mut crate::run::camp::Pull::default(),
            &mut None,
            &mut Output::default(),
            now
        ),
        Ok(())
    );
    for session in sessions {
        assert_eq!(session.host.camp_due(now), session.host.slot == 3);
        assert_eq!(session.host.goal_bound, session.host.slot != 3);
    }
}

fn sample(plan: &Plan, rig: &mut Rig, cache: &mut ZoneCache, second: u64) -> AgentStepInput {
    let mut now = rig.now + Duration::from_secs(second);
    rig.host.motion.test_clock(now);
    let orders = plan.coordinate(std::iter::once(&rig.host), now).unwrap();
    rig.host
        .prepare_ordered(Some(cache), now, &mut rig.output, false, Some(&orders));
    if second == 0 {
        acknowledge_speed(rig, true);
        now += Duration::from_millis(50);
        let next = plan.coordinate(std::iter::once(&rig.host), now).unwrap();
        rig.host
            .prepare_ordered(Some(cache), now, &mut rig.output, false, Some(&next));
    }
    rig.host
        .decide(now, None, &mut rig.output)
        .unwrap_or_else(|| panic!("missing sample at {second}"))
}

#[test]
fn camp_plan_preserves_recovery_between_the_two_health_thresholds() {
    let (plan, mut rigs) = party();
    let rig = &mut rigs[0];
    let mut cache = ready_zone();
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.receive(ClientEvent::World(WorldEvent::Despawn(42)));
    sample(&plan, rig, &mut cache, 0);
    for (second, percent) in [(6, 40), (7, 70)] {
        rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
            spawn_id: 9,
            percent,
        }));
        assert_eq!(
            sample(&plan, rig, &mut cache, second).obs.goal,
            GoalDirective::Rest { target_hp_pct: 85 }
        );
    }
}

#[test]
fn camp_plan_preserves_pursuit_beyond_the_first_contact_window() {
    let (plan, mut rigs) = party();
    let rig = &mut rigs[1];
    let mut cache = ready_zone();
    rig.host.start_group_run(rig.now, &mut rig.output);
    sample(&plan, rig, &mut cache, 0);
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 42,
        percent: 10,
    }));
    rig.receive(ClientEvent::World(WorldEvent::Position {
        spawn_id: 42,
        position: WorldPosition {
            y: 40.,
            z: 3.75,
            ..Default::default()
        },
        velocity: [0., 1., 0.],
        forward: 0.,
        turn: 0.,
    }));
    // The second beat is too late to start a fresh pursuit from the hit at zero.
    for second in [6, 11] {
        let actor = sample(&plan, rig, &mut cache, second).obs.target.unwrap();
        assert!(!actor.combat.is_hitting_me && actor.combat.goal_authorized);
    }
}

fn camp_floor() -> ZoneCache {
    let floor =
        eq_client_movement::fixtures::solid_box([-110., -3., -60.].into(), [70., 0., 60.].into());
    zone::cache::tests::meshed_zone(floor)
}

fn quiet_member(y: f32, enemy_y: f32) -> (Plan, Rig) {
    let args = planned();
    let launch = args
        .clients(group::roster_field)
        .unwrap()
        .into_iter()
        .nth(2)
        .unwrap();
    let mut rig = Rig::for_slot(launch.slot, launch.options, 64);
    rig.host.group = launch.group;
    rig.host.duration = Duration::from_secs(100);
    admit_beside(&mut rig, |me, enemy| {
        me.position.x = 1.;
        me.position.y = y;
        enemy.position.x = 1.;
        enemy.position.y = enemy_y;
    });
    rig.host.start_group_run(rig.now, &mut rig.output);
    (args.camp_plan.unwrap(), rig)
}

fn swing(rig: &mut Rig, source_id: u16, target_id: u16) {
    rig.receive(ClientEvent::World(WorldEvent::Damage(Damage {
        source_id,
        target_id,
        kind: 4,
        spell_id: None,
        outcome: DamageOutcome::Hit(1),
        push: None,
    })));
}

#[test]
fn returning_member_finishes_a_fleeing_attacker_before_walking_home() {
    for victim in [9, 43] {
        let (plan, mut rig) = quiet_member(-78., -72.);
        let mut cache = camp_floor();
        let mut member = attacker();
        member.spawn_id = 43;
        member.name = "Rin".into();
        member.kind = SpawnKind::Player;
        member.position.y = -76.;
        rig.receive(ClientEvent::World(WorldEvent::Group(
            eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: vec!["Rin".into()],
            },
        )));
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![member])));
        let returning = |step: &AgentStepInput| {
            assert!(matches!(step.obs.goal, GoalDirective::MoveTo { .. }));
        };
        returning(&sample(&plan, &mut rig, &mut cache, 0));
        rig.now += Duration::from_secs(1);
        swing(&mut rig, 999, 9); // Unknown damage alone must not turn us around.
        returning(&sample(&plan, &mut rig, &mut cache, 1));

        rig.now += Duration::from_secs(2);
        swing(&mut rig, 42, victim);
        let fight = sample(&plan, &mut rig, &mut cache, 1);
        assert!(matches!(fight.obs.goal, GoalDirective::HoldCamp { .. }));
        assert!(fight.obs.target.unwrap().combat.goal_authorized);
        rig.now += Duration::from_secs(1);
        rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
            spawn_id: 42,
            percent: 10,
        }));
        rig.receive(ClientEvent::World(WorldEvent::Position {
            spawn_id: 42,
            position: WorldPosition {
                x: 1.,
                y: -50.,
                z: 3.75,
                heading: 0.,
            },
            velocity: [0., 1., 0.],
            forward: 0.,
            turn: 0.,
        }));
        // Six seconds since the last swing. Only pursuit can authorize this target.
        let chase = sample(&plan, &mut rig, &mut cache, 5);
        let combat = &chase.obs.target.as_ref().unwrap().combat;
        assert!(!combat.is_hitting_me && combat.hitting_group_member.is_none());
        assert!(combat.goal_authorized);
        assert!(matches!(
            HeuristicMeleePolicy::default().decide(&chase).locomotion,
            LocomotionIntent::StickTarget { spawn_id: 42, .. }
        ));
        rig.now += Duration::from_secs(5);
        rig.receive(ClientEvent::World(WorldEvent::Despawn(42)));
        returning(&sample(&plan, &mut rig, &mut cache, 1));
    }
}

#[test]
fn walking_home_preserves_the_retry_deadline_for_an_unreachable_opponent() {
    let (plan, mut rig) = quiet_member(2., 30.);
    // Put a closed pen around the opponent, entirely on the camp floor.
    let faces = [
        ([-60., -3., -40.], [80., 0., 40.]),
        ([14., 0., -17.], [16., 20., 15.]),
        ([44., 0., -17.], [46., 20., 15.]),
        ([14., 0., -17.], [46., 20., -15.]),
        ([14., 0., 13.], [46., 20., 15.]),
    ]
    .into_iter()
    .flat_map(|(from, to)| eq_client_movement::fixtures::solid_box(from.into(), to.into()))
    .collect();
    let mut cache = zone::cache::tests::meshed_zone(faces);
    let start = rig.now;
    let orders = plan.coordinate(std::iter::once(&rig.host), start).unwrap();
    rig.host.prepare_ordered(
        Some(&mut cache),
        start,
        &mut rig.output,
        false,
        Some(&orders),
    );
    acknowledge_speed_at(&mut rig, true, 44.);
    let jobs = std::sync::Arc::new(eq_client_movement::fixtures::HeldRoutes::default());
    *rig.host.motion.test_driver() = eq_client_agent::AgentMovement::with_background(jobs.clone());
    let mut policy = HeuristicMeleePolicy::default();
    let mut authorized = false;
    loop {
        rig.now += Duration::from_millis(50);
        let now = rig.now;
        assert!(
            now - start < Duration::from_secs(20),
            "never gave up the target"
        );
        rig.host.motion.test_clock(now);
        let orders = plan.coordinate(std::iter::once(&rig.host), now).unwrap();
        rig.host
            .prepare_ordered(Some(&mut cache), now, &mut rig.output, false, Some(&orders));
        if let Some(step) = rig.host.decide(now, None, &mut rig.output) {
            let combat = &step.obs.target.as_ref().unwrap().combat;
            if authorized && !combat.goal_authorized {
                break;
            }
            authorized |= combat.goal_authorized;
            let reply = AgentActionReply {
                agent_id: step.agent_id,
                session_id: step.session_id,
                control_epoch: step.control_epoch,
                tick_id: step.tick_id,
                policy_version: 1,
                intent: policy.decide(&step),
            };
            assert!(rig.host.apply_reply(now, reply, &mut rig.output));
        }
        rig.host.advance(now);
        super::routes::answer(&mut rig);
        jobs.run();
    }
    assert!(rig.now - start >= Duration::from_secs(10));
    push(&mut rig, -36.);
    let outside = sample(&plan, &mut rig, &mut cache, 1);
    assert!(matches!(outside.obs.goal, GoalDirective::MoveTo { .. }));
    push(&mut rig, 0.);
    for second in [2, 59, 60] {
        let home = sample(&plan, &mut rig, &mut cache, second);
        assert!(matches!(home.obs.goal, GoalDirective::HoldCamp { .. }));
        let target = home.obs.target.unwrap();
        assert_eq!(target.spawn_id, 42);
        assert!(target.attackable);
        assert_eq!(
            rig.host
                .approach_deferred((42, target.revision), rig.now + Duration::from_secs(second)),
            second < 60
        );
        assert_eq!(target.combat.goal_authorized, second == 60, "at +{second}s");
    }
}

#[test]
fn camp_plan_walks_everyone_back_eighty_units_before_the_injured_sit() {
    let (plan, mut rigs) = party_at(1., -78.);
    let mut cache = camp_floor();
    let start = rigs.last().unwrap().now;
    for rig in &mut rigs {
        rig.now = start;
        rig.host.start_group_run(start, &mut rig.output);
        let fight = sample(&plan, rig, &mut cache, 0);
        assert!(matches!(fight.obs.goal, GoalDirective::HoldCamp { .. }));
        assert!(fight.obs.target.unwrap().combat.is_hitting_me);
        rig.now += Duration::from_millis(50);
        rig.receive(ClientEvent::World(WorldEvent::Despawn(42)));
        if rig.host.slot != 2 {
            rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
                spawn_id: 9,
                percent: 40,
            }));
        }
    }
    let mut policies: [HeuristicMeleePolicy; 3] = Default::default();
    let mut home = [false; 3];
    for frame in 2..400 {
        let now = start + Duration::from_millis(frame * 50);
        let orders = plan.coordinate(rigs.iter().map(|r| &r.host), now).unwrap();
        for (index, rig) in rigs.iter_mut().enumerate() {
            if home[index] {
                continue;
            }
            rig.now = now;
            rig.host.motion.test_clock(now);
            rig.host
                .prepare_ordered(Some(&mut cache), now, &mut rig.output, false, Some(&orders));
            if frame % 2 == 1 {
                let step = rig.host.decide(now, None, &mut rig.output).unwrap();
                let intent = policies[index].decide(&step);
                let [x, y, _] = step.obs.self_state.pos;
                if (x - 1.).hypot(y - 2.) <= 10. {
                    assert_home(rig, &step, &intent);
                    home[index] = true;
                    continue;
                }
                assert_eq!(
                    step.obs.goal,
                    GoalDirective::MoveTo {
                        x: 1.,
                        y: 2.,
                        z: 4.,
                        stop_radius: 10.,
                    }
                );
                assert_eq!(
                    intent.locomotion,
                    LocomotionIntent::NavigateTo {
                        x: 1.,
                        y: 2.,
                        z: 4.,
                        stop_radius: 10.,
                    }
                );
                assert_ne!(intent.combat.posture, Some(PostureChoice::Sit));
                let reply = AgentActionReply {
                    agent_id: step.agent_id,
                    session_id: step.session_id,
                    control_epoch: step.control_epoch,
                    tick_id: step.tick_id,
                    policy_version: 1,
                    intent,
                };
                assert!(rig.host.apply_reply(now, reply, &mut rig.output));
            }
            rig.host.advance(now);
            acknowledge_steps(rig, now);
        }
        if home.iter().all(|&arrived| arrived) {
            return;
        }
    }
    panic!("members home within 20 seconds: {home:?}");
}

fn assert_home(rig: &Rig, step: &AgentStepInput, intent: &AgentIntent) {
    let agent = rig.host.controller.as_ref().unwrap();
    assert!(agent.armed());
    let launch = rig.host.options.goal_source(9, &[]).unwrap();
    assert_eq!(agent.base_goal(), launch.base());
    if rig.host.slot == 2 {
        assert_eq!(&step.obs.goal, launch.base());
        assert_ne!(intent.combat.posture, Some(PostureChoice::Sit));
    } else {
        assert_eq!(step.obs.goal, GoalDirective::Rest { target_hp_pct: 85 });
        assert_eq!(intent.combat.posture, Some(PostureChoice::Sit));
    }
}

fn push(rig: &mut Rig, distance: f32) {
    let mut position = rig.host.world.player().unwrap().position;
    position.y = 2. + distance;
    rig.receive(ClientEvent::World(motion(MotionAnswer::Sent {
        created: rig.now,
        position,
        refused: None,
    })));
}

#[test]
fn only_a_push_beyond_the_outer_circle_interrupts_recovery() {
    let (plan, mut rigs) = party_at(1., 12.);
    let rig = &mut rigs[0];
    let mut cache = camp_floor();
    let mut policy = HeuristicMeleePolicy::default();
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.receive(ClientEvent::World(WorldEvent::Despawn(42)));
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 9,
        percent: 40,
    }));
    let first = sample(&plan, rig, &mut cache, 0);
    assert_eq!(
        policy.decide(&first).combat.posture,
        Some(PostureChoice::Sit)
    );
    rig.receive(ClientEvent::World(WorldEvent::Posture {
        spawn_id: 9,
        posture: PostureState::Sitting,
    }));
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 9,
        percent: 70,
    }));
    for (second, distance) in [(1, 11.), (2, 30.)] {
        push(rig, distance);
        let seated = sample(&plan, rig, &mut cache, second);
        assert_eq!(seated.episode_id, first.episode_id);
        assert_eq!(seated.obs.goal, GoalDirective::Rest { target_hp_pct: 85 });
        let intent = policy.decide(&seated);
        assert_eq!(intent.combat.posture, None);
        assert_eq!(intent.locomotion, LocomotionIntent::Idle);
    }
    push(rig, 30.1);
    let outside = sample(&plan, rig, &mut cache, 3);
    assert!(matches!(outside.obs.goal, GoalDirective::MoveTo { .. }));
    assert_eq!(
        policy.decide(&outside).combat.posture,
        Some(PostureChoice::Stand)
    );
    rig.receive(ClientEvent::World(WorldEvent::Posture {
        spawn_id: 9,
        posture: PostureState::Standing,
    }));
    let standing = sample(&plan, rig, &mut cache, 4);
    assert_eq!(
        policy.decide(&standing).locomotion,
        LocomotionIntent::NavigateTo {
            x: 1.,
            y: 2.,
            z: 4.,
            stop_radius: 10.,
        }
    );
}

#[test]
fn a_blocked_member_can_stop_only_after_five_quiet_seconds_inside_camp() {
    let (plan, mut rigs) = party_at(1., 42.);
    let rig = &mut rigs[0];
    let mut cache = camp_floor();
    rig.host.start_group_run(rig.now, &mut rig.output);
    rig.receive(ClientEvent::World(WorldEvent::Despawn(42)));
    rig.receive(ClientEvent::World(WorldEvent::HealthPercent {
        spawn_id: 9,
        percent: 40,
    }));
    // The first six seconds outside do not count. A half-unit gain
    // restarts the timer. Small oscillations against the obstacle do not.
    for (second, distance) in [
        (0, 40.),
        (6, 40.),
        (7, 22.),
        (11, 21.5),
        (12, 21.4),
        (15, 21.6),
    ] {
        push(rig, distance);
        let step = sample(&plan, rig, &mut cache, second);
        assert!(
            matches!(step.obs.goal, GoalDirective::MoveTo { .. }),
            "at {second}s"
        );
        assert!(matches!(
            HeuristicMeleePolicy::default().decide(&step).locomotion,
            LocomotionIntent::NavigateTo { .. }
        ));
    }
    let stopped = sample(&plan, rig, &mut cache, 16);
    let intent = HeuristicMeleePolicy::default().decide(&stopped);
    assert_home(rig, &stopped, &intent);
    assert_eq!(intent.locomotion, LocomotionIntent::Idle);
}

#[test]
fn an_attacker_without_a_model_name_can_be_selected_but_markers_and_carriers_cannot() {
    let (plan, mut rig) = quiet_member(2., 6.);
    let spawns = [(46, 9999), (47, 127), (48, 240), (49, 72), (50, 114)].map(|(spawn_id, race)| {
        SpawnState {
            spawn_id,
            race,
            ..attacker()
        }
    });
    rig.receive(ClientEvent::World(WorldEvent::Spawns(spawns.into())));
    swing(&mut rig, 46, 9);
    let step = sample(&plan, &mut rig, &mut camp_floor(), 0);
    for id in 47..=50 {
        let spawn = rig.host.world.spawn(id).unwrap();
        assert!(matches!(
            rig.host.motion.radius(spawn),
            eq_client_agent::ModelRadius::Unavailable
        ));
        assert!(!step.obs.nearby.iter().any(|a| a.spawn_id == id));
    }
    let threat = step.obs.nearby.iter().find(|a| a.spawn_id == 46).unwrap();
    assert_eq!(
        threat.body_radius.to_bits(),
        step.obs.target.as_ref().unwrap().body_radius.to_bits()
    );
    let intent = HeuristicMeleePolicy::default().decide(&step);
    assert!(
        matches!(
            intent.combat.target,
            Some(eq_client_agent::TargetAction::Select { spawn_id: 46, .. })
        ),
        "{intent:?}"
    );
}

#[test]
fn a_missing_model_uses_the_human_stand_in_for_an_unselected_attacker() {
    let (plan, mut rig) = quiet_member(2., 6.);
    let mut enemy = attacker();
    enemy.spawn_id = 46;
    enemy.race = 39;
    let mut marker = attacker();
    marker.spawn_id = 47;
    marker.race = 127;
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![enemy, marker])));
    swing(&mut rig, 46, 9);
    let step = sample(&plan, &mut rig, &mut camp_floor(), 0);
    assert!(!step.obs.nearby.iter().any(|a| a.spawn_id == 47));
    let threat = step.obs.nearby.iter().find(|a| a.spawn_id == 46).unwrap();
    assert!(threat.combat.is_hitting_me && threat.combat.goal_authorized);
    assert_eq!(
        threat.body_radius.to_bits(),
        step.obs.target.unwrap().body_radius.to_bits()
    );
}
