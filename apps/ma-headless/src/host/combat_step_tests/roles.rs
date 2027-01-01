use super::*;
use eq_network_game::chat::{ChatCommand, OutboundChat};

fn seated_watcher() -> (Party, ZoneCache) {
    let meditate::Cleric { mut rig, floor, .. } = meditate::Cleric::seated();
    let names = ["Example", "Tarin", "Tavi"].map(String::from);
    rig.host.agents = names.to_vec();
    rig.host.until = Some(rig.now + Duration::from_secs(120));
    add_members(&mut rig, 1, true, 1, names);
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"] = serde_json::json!(["healer", "puller", "main-tank"]);
    let party = Party {
        slots: vec![Session::offline(rig.host)],
        sent: vec![rig.sent],
        plan: serde_json::from_value(plan).unwrap(),
        pull: Pull::default(),
        output: rig.output,
        start: rig.now + Duration::from_millis(250),
        sighting: None,
    };
    (party, floor)
}

fn posture(p: &mut Party, floor: &mut ZoneCache, second: u64) -> Option<Posture> {
    let now = p.start + Duration::from_secs(second);
    p.pull.apply(&p.plan, &mut p.slots, now);
    let host = &mut p.slots[0].host;
    host.motion.test_clock(now);
    host.prepare(Some(floor), now, &mut p.output);
    let _ = host.decide(now, None, &mut p.output);
    p.sent[0].try_iter().find_map(meditate::requested)
}

fn stand_for_pull(p: &mut Party, floor: &mut ZoneCache) {
    retreat::line_at(p, 0, "Tarin", "inc a patrol", 1);
    assert_eq!(posture(p, floor, 1), Some(Posture::Standing));
    p.event(
        0,
        1,
        WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Standing,
        },
    );
}

#[test]
fn the_cleric_stands_before_contact_and_sits_after_the_fight() {
    let (mut p, mut floor) = seated_watcher();
    stand_for_pull(&mut p, &mut floor);
    assert_eq!(posture(&mut p, &mut floor, 3), None);
    p.swing(0, 4, 42, 44);
    for t in [4, 5] {
        assert_eq!(posture(&mut p, &mut floor, t), None);
    }
    p.event(0, 6, WorldEvent::Despawn(42));
    assert_eq!(posture(&mut p, &mut floor, 10), Some(Posture::Sitting));
}

#[test]
fn only_the_current_puller_can_open_or_cancel_the_watch() {
    let (mut p, mut floor) = seated_watcher();
    retreat::line_at(&mut p, 0, "Tavi", "inc", 0);
    assert_eq!(posture(&mut p, &mut floor, 0), None);
    stand_for_pull(&mut p, &mut floor);
    retreat::line_at(&mut p, 0, "Tavi", "pull cancelled", 2);
    assert_eq!(posture(&mut p, &mut floor, 2), None);
    retreat::line_at(&mut p, 0, "Tarin", "pull cancelled", 3);
    assert_eq!(posture(&mut p, &mut floor, 3), Some(Posture::Sitting));
}

#[test]
fn only_a_fresh_call_counts_when_the_tank_takes_over() {
    let (mut p, mut floor) = seated_watcher();
    retreat::line_at(&mut p, 0, "Tavi", "inc", 0);
    assert_eq!(posture(&mut p, &mut floor, 0), None);
    p.event(
        0,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 44,
            percent: 0,
        },
    );
    assert_eq!(posture(&mut p, &mut floor, 1), None);
    retreat::line_at(&mut p, 0, "Tavi", "inc", 2);
    assert_eq!(posture(&mut p, &mut floor, 2), Some(Posture::Standing));
}

#[test]
fn an_unseen_pull_keeps_the_cleric_up_for_95_seconds() {
    let (mut p, mut floor) = seated_watcher();
    stand_for_pull(&mut p, &mut floor);
    // The call came at second one. A monk can still be returning after a minute.
    for t in [61, 95] {
        assert_eq!(posture(&mut p, &mut floor, t), None);
    }
    assert_eq!(posture(&mut p, &mut floor, 96), Some(Posture::Sitting));
}

fn frame(party: &mut Party, second: u64) {
    let mut args = planned();
    args.camp_plan = Some(party.plan.clone());
    crate::run::prepare_frame(
        &mut party.slots,
        &args,
        &mut party.pull,
        &mut None,
        &mut party.output,
        party.start + Duration::from_secs(second),
    )
    .unwrap();
}

pub(super) fn lines(party: &Party, slot: usize) -> Vec<String> {
    party.sent[slot]
        .try_iter()
        .filter_map(|command| {
            if let ClientCommand::Chat(stamped) = command
                && let ChatCommand::InAdmission {
                    message: OutboundChat::Group(text),
                    ..
                } = &stamped.command
            {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect()
}

pub(super) fn death(id: u32) -> WorldEvent {
    WorldEvent::Death(eq_client_core::Death {
        spawn_id: id,
        killer_id: 42,
        corpse_id: id,
        bind_zone_id: 0,
        killing_blow: None,
        corpse_name: None,
    })
}

#[test]
fn planned_roles_speak_once_at_start() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    frame(&mut party, 0);
    frame(&mut party, 11);
    assert_eq!(lines(&party, 0), ["pulling"]);
    assert_eq!(lines(&party, 1), ["tanking"]);
    assert_eq!(lines(&party, 2), Vec::<String>::new());
}

#[test]
fn the_next_living_member_calls_and_walks_after_the_pullers_death() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["essential_roles"] = serde_json::json!(["main-tank"]);
    party.plan = serde_json::from_value(plan).unwrap();
    frame(&mut party, 0);
    for slot in [1, 2] {
        // A real announcement from the previous holder dies with that spawn.
        retreat::line(&mut party, slot, "Rin", "pulling");
        party.event(slot, 1, death(43));
    }
    party.event(0, 1, death(9));
    frame(&mut party, 1);
    handover::decision(&mut party, 1, 11);
    frame(&mut party, 11);
    assert_eq!(lines(&party, 1), ["tanking", "pulling"]);
    assert_eq!(lines(&party, 2), Vec::<String>::new());
    assert!(matches!(
        party.slots[1].host.camp_phase,
        Some(Phase::WalkOut(_))
    ));
}

#[test]
fn a_returning_earlier_member_settles_disagreeing_views_over_group_chat() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    for slot in [1, 2] {
        party.event(slot, 1, death(43));
    }
    party.event(0, 1, death(9));
    // Only the last member saw the tank fall. The original puller
    // is still missing, so there has been no reunion at the anchor.
    party.event(2, 1, death(44));
    frame(&mut party, 1);
    assert_eq!(lines(&party, 1), ["pulling"]);
    assert_eq!(lines(&party, 2), ["pulling"]);

    let mut tank = attacker();
    tank.kind = SpawnKind::Player;
    tank.name = "Tarin".into();
    tank.spawn_id = 91;
    tank.position.y = 2.;
    party.event(2, 1, WorldEvent::Spawns(vec![tank]));
    retreat::line(&mut party, 2, "Tarin", "pulling?");
    retreat::line(&mut party, 2, "Visitor", "pulling");
    retreat::line(&mut party, 1, "Tavi", "pulling");
    handover::decision(&mut party, 2, 2);
    frame(&mut party, 2);
    assert!(party.pull.in_flight(3));
    retreat::line(&mut party, 2, "Tarin", "PULLING!");
    frame(&mut party, 3);
    assert!(!party.pull.in_flight(3));
    assert_eq!(party.slots[2].host.camp_phase, Some(Phase::Hold));
    handover::decision(&mut party, 1, 4);
    frame(&mut party, 4);
    assert!(party.pull.in_flight(2));
}

#[test]
fn a_missing_member_alone_does_not_change_the_order() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    for slot in [1, 2] {
        party.event(slot, 1, WorldEvent::Despawn(43));
    }
    frame(&mut party, 1);
    assert_eq!(lines(&party, 1), ["tanking"]);
    assert_eq!(lines(&party, 2), Vec::<String>::new());
}

#[test]
fn the_successor_waits_until_it_sees_the_tank_at_camp() {
    let mut party = Party::setup(Some(&mut camp_floor()));
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["roles"] = serde_json::json!(["puller", "melee-dps", "main-tank"]);
    party.plan = serde_json::from_value(plan).unwrap();
    party.event(1, 1, death(43));
    party.event(0, 1, death(9));
    party.event(1, 1, WorldEvent::Despawn(90));
    frame(&mut party, 1);
    handover::decision(&mut party, 1, 2);
    frame(&mut party, 2);
    assert_eq!(lines(&party, 1), ["pulling"]);
    assert!(!party.pull.in_flight(2));
    let mut member = attacker();
    member.spawn_id = 91;
    member.name = "Tavi".into();
    member.kind = SpawnKind::Player;
    member.position.y = 2.;
    party.event(1, 3, WorldEvent::Spawns(vec![member]));
    handover::decision(&mut party, 1, 3);
    frame(&mut party, 3);
    assert!(party.pull.in_flight(2));
}

#[test]
fn a_seated_agent_delays_the_pull_but_a_seated_person_does_not() {
    use eq_client_core::PostureState::{Sitting, Standing};
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["essential_players"] = serde_json::json!(["Tavi"]);
    for (tank, person, leaves) in [
        (Standing, Standing, true),
        (Standing, Sitting, true),
        (Sitting, Standing, false),
    ] {
        let mut party = Party::setup(Some(&mut camp_floor()));
        party.plan = serde_json::from_value(plan.clone()).unwrap();
        for (spawn_id, posture) in [(44, tank), (90, person)] {
            party.event(0, 0, WorldEvent::Posture { spawn_id, posture });
        }
        frame(&mut party, 0);
        assert_eq!(party.pull.in_flight(1), leaves, "{tank:?} {person:?}");
    }
}
