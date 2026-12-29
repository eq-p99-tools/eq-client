use super::*;
use crate::run::camp::{Phase, Plan};
use eq_client_agent::{CombatRole, GoalDirective, HeuristicMeleePolicy, PostureChoice};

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
fn camp_plan_checks_the_last_slot_before_anyone_gets_the_wrong_anchor() {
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
            &mut None,
            &mut Output::default(),
            now
        ),
        Err("group outside the camp plan zone (slot 3 in qeynos)".into())
    );
    for session in sessions {
        assert!(session.host.camp_due(now));
        assert!(!session.host.goal_bound);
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
        eq_client_movement::fixtures::solid_box([-60., -3., -110.].into(), [60., 0., 60.].into());
    zone::cache::tests::meshed_zone(floor)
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
