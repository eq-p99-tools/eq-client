use super::*;
use crate::run::camp::Plan;
use eq_client_agent::{CombatRole, GoalDirective};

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
    let args = planned();
    let rigs = args
        .clients(group::roster_field)
        .unwrap()
        .into_iter()
        .map(|launch| {
            let mut rig = Rig::for_slot(launch.slot, launch.options, 32);
            rig.host.group = launch.group;
            admit_fight(&mut rig, 4, |_, _| {});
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
        assert!(!setup.starts_hold(rig.host.slot));
        rig.host.start_group_run(now, &mut rig.output);
    }
    let orders = plan
        .coordinate(rigs.iter().rev().map(|r| &r.host), now)
        .unwrap();
    for rig in &mut rigs {
        assert!(orders.starts_hold(rig.host.slot));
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
    assert!((1..=3).all(|slot| !next.starts_hold(slot)));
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
