use super::*;

const WATCH: f32 = -97.;
const WAIT: Phase = Phase::Defend([1., WATCH, 4.]);
const ORIGINAL: [u16; 3] = [43, 44, 90];
const RESPAWN: [u16; 3] = [143, 144, 190];

fn show(p: &mut Party, slot: usize, other: usize, y: f32) {
    show_as(p, slot, other, y, ORIGINAL[other], 3);
}

fn show_as(p: &mut Party, slot: usize, other: usize, y: f32, id: u16, second: u64) {
    let mut peer = attacker();
    peer.kind = SpawnKind::Player;
    peer.name = ["Rin", "Tarin", "Tavi"][other].into();
    peer.spawn_id = id;
    peer.position.x = 1.;
    peer.position.y = y;
    p.event(slot, second, WorldEvent::Spawns(vec![peer]));
}

fn hp(p: &mut Party, slot: usize, second: u64, spawn_id: u16, percent: u8) {
    p.event(
        slot,
        second,
        WorldEvent::HealthPercent { spawn_id, percent },
    );
}

// Include the zone header and collision view so the same direct-walk
// probe used by the live walker decides when the agent stops.
fn wake(p: &mut Party, slot: usize, y: f32) {
    wake_in(p, slot, y, 8, 3);
}

fn wake_in(p: &mut Party, slot: usize, y: f32, session: u64, second: u64) {
    let now = p.start + Duration::from_secs(second);
    let host = &mut p.slots[slot].host;
    host.receive(
        ClientEvent::Progress(ConnectionStage::ConnectingZone),
        now,
        &mut p.output,
    );
    for update in entry() {
        let WorldUpdate::Game(mut event) = update else {
            continue;
        };
        if let WorldEvent::Entered {
            session_id,
            player,
            capabilities,
            ..
        } = &mut event
        {
            *session_id = session;
            capabilities.extend([Capability::Moving, Capability::Talking, Capability::Combat]);
            player.name = ["Rin", "Tarin", "Tavi"][slot].into();
            player.position.x = 1.;
            player.position.y = y;
        }
        host.receive(ClientEvent::World(event), now, &mut p.output);
    }
    host.receive(
        ClientEvent::Progress(ConnectionStage::Ready),
        now,
        &mut p.output,
    );
    let mut cache = zone::cache::tests::meshed_zone(eq_client_movement::fixtures::solid_box(
        [-280., -3., -60.].into(),
        [70., 0., 60.].into(),
    ));
    host.motion
        .prepare(&mut cache, &host.world, &host.queue, now);
    roster(p, slot, second);
}

fn bound() -> Party {
    let mut p = Party::setup(Some(&mut camp_floor()));
    die(&mut p, 1, 1);
    wake(&mut p, 1, WATCH);
    p
}

fn two_returnees() -> Party {
    returning_to(2.)
}

fn returning_to(survivor_y: f32) -> Party {
    let mut p = Party::setup(Some(&mut camp_floor()));
    for slot in [1, 2] {
        die(&mut p, slot, 1);
    }
    for slot in [1, 2] {
        wake(&mut p, slot, -248.);
        show(&mut p, slot, 0, survivor_y);
        let other = 3 - slot;
        show_as(&mut p, slot, other, -248., RESPAWN[other], 3);
        hp(&mut p, slot, 3, RESPAWN[other], 100);
        hp(&mut p, slot, 3, 43, 100);
    }
    p.step(3);
    for slot in [1, 2] {
        assert_eq!(p.slots[slot].host.camp_phase, Some(Phase::Return));
    }
    p
}

// Feed the walker its accepted step and the other returnees the same position.
fn walk_back(p: &mut Party, slot: usize, second: u64, y: f32) {
    walk_back_in(p, slot, second, y, (8, RESPAWN[slot]));
}

fn walk_back_in(p: &mut Party, slot: usize, second: u64, y: f32, life: (u64, u16)) {
    let (session_id, spawn_id) = life;
    let position = WorldPosition {
        x: 1.,
        y,
        z: 4.,
        heading: 0.,
    };
    p.event(
        slot,
        second,
        WorldEvent::MotionAnswer(Admitted {
            session_id,
            event: MotionAnswer::Sent {
                created: p.start + Duration::from_secs(second),
                position,
                refused: None,
            },
        }),
    );
    for other in 0..3 {
        if other != slot && p.slots[other].host.retreat.bound() {
            p.event(
                other,
                second,
                WorldEvent::Position {
                    spawn_id,
                    position,
                    velocity: [0.; 3],
                    forward: 0.,
                    turn: 0.,
                },
            );
        }
    }
}

fn assert_returning(p: &Party, slot: usize) {
    let host = &p.slots[slot].host;
    assert!(host.retreat.bound() && !host.retreat.before_return());
    // The normal camp goal can engage an active attacker immediately
    // (Hold) or walk to the anchor (Return). Neither defends the watch.
    assert!(matches!(host.camp_phase, Some(Phase::Return | Phase::Hold)));
}

fn exchange_readiness(p: &mut Party, second: u64) {
    let now = p.start + Duration::from_secs(second);
    for slot in [1, 2] {
        assert_eq!(p.slots[slot].host.camp_phase, Some(WAIT));
        assert!(p.slots[slot].host.group_line(now, false));
        assert!(
            roles::lines(p, slot)
                .iter()
                .any(|line| line == "ready to return")
        );
    }
    line_at(p, 1, "Tavi", "ready to return", second);
    line_at(p, 2, "Tarin", "ready to return", second);
    p.step(second + 1);
    for slot in [1, 2] {
        assert_returning(p, slot);
    }
}

fn full_wipe() -> Party {
    let mut p = Party::setup(Some(&mut camp_floor()));
    for slot in [2, 1, 0] {
        die(&mut p, slot, 1);
    }
    for slot in 0..3 {
        wake(&mut p, slot, -248.);
        for (other, id) in RESPAWN.into_iter().enumerate() {
            if slot != other {
                show_as(&mut p, slot, other, -248., id, 3);
                hp(&mut p, slot, 3, id, 100);
            }
        }
    }
    p.step(3);
    p
}

fn announce_arrival(p: &mut Party, slot: usize, second: u64, lost: bool) {
    let now = p.start + Duration::from_secs(second);
    assert!(p.slots[slot].host.group_line(now, false));
    assert!(
        roles::lines(p, slot)
            .iter()
            .any(|line| line == "ready to return")
    );
    if !lost {
        for other in 0..3 {
            if other != slot {
                line_at(
                    p,
                    other,
                    ["Rin", "Tarin", "Tavi"][slot],
                    "ready to return",
                    second,
                );
            }
        }
    }
}

fn staggered_arrivals(order: [usize; 3], spread: bool, unheard: bool) {
    let mut p = full_wipe();
    let [first, next, last] = order;
    // Translate the recorded stopping points onto the fixture's approach.
    let mut points = [-425., -424.8, -425.9].map(|y| y + 330.);
    let mut stops = [-422.6, -422.4, -423.5].map(|y| y + 330.);
    if spread {
        points[last] = WATCH;
        stops[first] = WATCH + 3.3;
        stops[next] = WATCH + 6.5;
    }
    for (slot, second) in [(first, 15), (next, 18)] {
        walk_back(&mut p, slot, second, points[slot]);
        p.step(second);
        announce_arrival(&mut p, slot, second, unheard && slot == next);
        walk_back(&mut p, slot, second + 1, stops[slot]);
        p.step(second + 1);
    }
    walk_back(&mut p, last, 20, points[last] - 40.);
    p.step(20);
    for slot in [first, next] {
        assert!(p.slots[slot].host.retreat.before_return());
    }
    assert!(!p.slots[last].host.retreat.call_at_watch());
    walk_back(&mut p, last, 21, points[last]);
    p.step(21);
    announce_arrival(&mut p, last, 21, false);
    walk_back(&mut p, last, 22, stops[last]);
    p.step(22);
    for slot in order {
        assert_returning(&p, slot);
    }
}

#[test]
fn three_coasting_returnees_leave_in_every_order_even_with_a_lost_call() {
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        staggered_arrivals(order, false, false);
        staggered_arrivals(order, false, true);
        staggered_arrivals(order, true, false);
        staggered_arrivals(order, true, true);
    }
}

// The last one entered the zone after both calls, and the others set off
// as it came into view. What they do next must not hold it back.
fn last_one_follows(ahead: f32) {
    let mut p = full_wipe();
    for session in &mut p.slots {
        session.host.until = Some(p.start + Duration::from_secs(300));
    }
    for (slot, second) in [(0, 15), (1, 18)] {
        walk_back(&mut p, slot, second, WATCH);
        p.step(second);
        announce_arrival(&mut p, slot, second, true);
    }
    line_at(&mut p, 0, "Tarin", "ready to return", 18);
    line_at(&mut p, 1, "Rin", "ready to return", 18);
    walk_back(&mut p, 2, 20, WATCH - 40.);
    p.step(20);
    walk_back(&mut p, 2, 21, WATCH - 14.);
    p.step(21);
    assert_returning(&p, 0);
    assert_returning(&p, 1);
    assert_eq!(p.slots[2].host.camp_phase, Some(Phase::Return));
    for slot in [0, 1] {
        walk_back(&mut p, slot, 22, ahead);
    }
    walk_back(&mut p, 2, 22, WATCH);
    p.step(22);
    announce_arrival(&mut p, 2, 22, false);
    let mut left = None;
    for second in 23..200 {
        p.step(second);
        if !p.slots[2].host.retreat.before_return() {
            left = Some(second);
            break;
        }
    }
    assert!(left.is_some_and(|at| at <= 24), "{ahead}: {left:?}");
}

#[test]
fn the_last_one_follows_those_who_left_when_it_came_into_view() {
    for ahead in [WATCH + 30., -40.] {
        last_one_follows(ahead);
    }
}

#[test]
fn a_dead_speakers_arrival_does_not_cover_their_next_life() {
    let mut p = full_wipe();
    walk_back(&mut p, 0, 15, WATCH);
    p.step(15);
    announce_arrival(&mut p, 0, 15, false);
    line_at(&mut p, 0, "Tarin", "ready to return", 16);
    p.step(16);
    p.event(0, 17, roles::death(u32::from(RESPAWN[1])));
    show_as(&mut p, 0, 1, WATCH - 40., 244, 18);
    hp(&mut p, 0, 18, 244, 100);
    walk_back(&mut p, 2, 18, WATCH);
    p.step(18);
    assert!(p.slots[0].host.retreat.before_return());
    line_at(&mut p, 0, "Tarin", "ready to return", 19);
    p.step(19);
    assert_returning(&p, 0);
}

#[test]
fn a_call_that_arrives_after_its_speaker_died_counts_for_no_one() {
    let mut p = full_wipe();
    walk_back(&mut p, 2, 15, WATCH);
    walk_back(&mut p, 0, 15, WATCH);
    p.step(15);
    announce_arrival(&mut p, 0, 15, false);
    p.event(0, 16, roles::death(u32::from(RESPAWN[1])));
    line_at(&mut p, 0, "Tarin", "ready to return", 16);
    p.step(16);
    show_as(&mut p, 0, 1, WATCH - 40., 244, 18);
    hp(&mut p, 0, 18, 244, 100);
    p.step(18);
    assert!(p.slots[0].host.retreat.before_return());
}

#[test]
fn a_second_full_wipe_starts_the_wait_from_nothing() {
    const AGAIN: [u16; 3] = [243, 244, 290];
    let mut p = full_wipe();
    for session in &mut p.slots {
        session.host.until = Some(p.start + Duration::from_secs(600));
    }
    for (slot, second) in [(0, 15), (1, 18), (2, 21)] {
        walk_back(&mut p, slot, second, WATCH);
        p.step(second);
        announce_arrival(&mut p, slot, second, false);
    }
    p.step(22);
    for slot in 0..3 {
        assert_returning(&p, slot);
    }
    // All three die again before any of the calls has expired.
    for slot in 0..3 {
        for (other, id) in RESPAWN.into_iter().enumerate() {
            let id = if other == slot { 9 } else { id };
            p.event(slot, 30, roles::death(u32::from(id)));
        }
    }
    for slot in 0..3 {
        wake_in(&mut p, slot, -248., 9, 33);
        for (other, id) in AGAIN.into_iter().enumerate() {
            if slot != other {
                show_as(&mut p, slot, other, -248., id, 33);
                hp(&mut p, slot, 33, id, 100);
            }
        }
    }
    p.step(33);
    for (slot, second) in [(0, 45), (1, 48)] {
        walk_back_in(&mut p, slot, second, WATCH, (9, AGAIN[slot]));
        p.step(second);
        assert_eq!(p.slots[slot].host.camp_phase, Some(WAIT));
        announce_arrival(&mut p, slot, second, false);
    }
    // The first death's limit ends at 181 s and must not release them.
    for second in [60, 185, 209] {
        p.step(second);
        for slot in 0..2 {
            assert_eq!(p.slots[slot].host.camp_phase, Some(WAIT), "{second}");
        }
    }
    p.step(210);
    for slot in 0..2 {
        assert_returning(&p, slot);
    }
}

#[test]
fn both_returnees_join_a_surviving_fighter_on_either_side_of_the_camp_edge() {
    for distance in [30., 33., 42.] {
        let y = 2. + distance;
        let mut p = returning_to(y);
        walk_back(&mut p, 1, 15, WATCH);
        for slot in [1, 2] {
            attack_seen_by(&mut p, slot, 15, (55, 43), y);
        }
        p.step(15);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        walk_back(&mut p, 2, 18, WATCH);
        for slot in [1, 2] {
            p.swing(slot, 18, 55, 43);
        }
        p.step(18);
        exchange_readiness(&mut p, 18);
    }
}

#[test]
fn two_reinforce_one_survivor_against_three_attackers_only_after_both_arrive() {
    let mut p = two_returnees();
    walk_back(&mut p, 1, 15, WATCH);
    for slot in [1, 2] {
        for id in 50..53 {
            let mut npc = attacker();
            npc.spawn_id = id;
            p.event(slot, 15, WorldEvent::Spawns(vec![npc]));
            p.swing(slot, 15, id, 43);
        }
        hp(&mut p, slot, 15, 43, 90);
    }
    p.step(15);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    assert!(p.slots[1].host.retreat.call_at_watch());

    walk_back(&mut p, 2, 22, -155.);
    for slot in [1, 2] {
        p.swing(slot, 22, 50, 43);
    }
    p.step(22);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    assert_eq!(p.slots[2].host.camp_phase, Some(Phase::Return));
    assert!(p.slots[1].host.retreat.call_at_watch());

    walk_back(&mut p, 2, 27, WATCH);
    for slot in [1, 2] {
        for id in 50..53 {
            p.swing(slot, 27, id, 43);
        }
        hp(&mut p, slot, 27, 43, 65);
    }
    p.step(27);
    exchange_readiness(&mut p, 27);
}

#[test]
fn a_returnee_defends_itself_while_waiting_at_the_watch() {
    let mut p = bound();
    p.step(3);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    attack_at(&mut p, 4, (55, 9), WATCH);
    p.step(4);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    let now = p.start + Duration::from_secs(4);
    assert!(p.slots[1].host.camp_member(now).unwrap().fighting);
}

#[test]
fn group_bars_show_two_fighters_or_five_quiet_seconds_even_without_swings() {
    for held in [false, true] {
        let mut p = bound();
        // Keep a required companion out of sight so gathering cannot
        // independently release the watcher after both bars arrive.
        p.plan.essential_players.push("Guest".into());
        show(&mut p, 1, 0, 2.);
        show(&mut p, 1, 2, 3.);
        hp(&mut p, 1, 3, 43, 90);
        p.step(3);
        p.step(10);
        // No health report yet for the second member.
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        hp(&mut p, 1, 11, 90, 95);
        hp(&mut p, 1, 11, 43, 70);
        p.step(11);
        hp(&mut p, 1, 15, 43, 80);
        if held {
            hp(&mut p, 1, 15, 90, 85);
        }
        p.step(15);
        assert_eq!(
            p.slots[1].host.camp_phase,
            Some(if held { Phase::Return } else { WAIT })
        );
        p.step(16);
        assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
    }
}

#[test]
fn an_empty_camp_needs_the_group_at_watch_and_a_local_end_of_stun() {
    let mut p = bound();
    show(&mut p, 1, 0, WATCH);
    // A stale position leaves only the specific arrival call as evidence.
    show(&mut p, 1, 2, WATCH - 40.);
    for (second, state) in [(3, StunState::Stunned), (12, StunState::Clear)] {
        p.event(
            1,
            second,
            WorldEvent::ControlAnswer(Admitted {
                session_id: 8,
                event: ControlAnswer::Stun {
                    revision: second,
                    state,
                },
            }),
        );
        p.step(second);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        assert_eq!(p.slots[1].host.retreat.call_at_watch(), second == 12);
    }
    let now = p.start + Duration::from_secs(12);
    assert!(p.slots[1].host.group_line(now, false));
    assert!(
        roles::lines(&p, 1)
            .iter()
            .any(|line| line == "ready to return")
    );
    line_at(&mut p, 1, "Rin", "ready to return", 13);
    line_at(&mut p, 1, "Tavi", "ready", 13);
    p.step(13);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    p.event(
        1,
        14,
        WorldEvent::Position {
            spawn_id: 43,
            position: WorldPosition {
                x: 1.,
                y: WATCH + 20.,
                z: 4.,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    line_at(&mut p, 1, "Tavi", "ready to return", 14);
    p.step(14);
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
    p.event(1, 15, WorldEvent::Despawn(43));
    p.step(15);
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
}

#[test]
fn a_later_death_restarts_the_one_wait_and_a_missing_peer_cannot_extend_it() {
    let mut p = bound();
    let mut plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../examples/camp.json")).unwrap();
    plan["longest_wait_secs"] = 12.into();
    p.plan = serde_json::from_value(plan).unwrap();
    show(&mut p, 1, 0, 2.);
    p.step(3);
    p.event(1, 5, roles::death(43));
    for second in [6, 15, 16, 17] {
        p.step(second);
        assert_eq!(
            p.slots[1].host.camp_phase,
            Some(if second == 17 { Phase::Return } else { WAIT })
        );
    }
}

#[test]
fn two_reinforce_a_survivor_who_takes_no_damage_even_after_five_seconds() {
    let mut p = two_returnees();
    walk_back(&mut p, 1, 15, WATCH);
    for slot in [1, 2] {
        let mut enemy = attacker();
        enemy.name = "a_patrol003".into();
        p.event(slot, 15, WorldEvent::Spawns(vec![enemy]));
    }
    for second in [15, 21] {
        p.step(second);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    }
    walk_back(&mut p, 2, 30, WATCH);
    p.step(30);
    exchange_readiness(&mut p, 30);
}

#[test]
fn one_returnee_goes_immediately_with_one_or_two_fighters_and_no_one_missing() {
    for both in [false, true] {
        let mut p = bound();
        show(&mut p, 1, 0, 2.);
        show(&mut p, 1, 2, 27.);
        hp(&mut p, 1, 3, 43, 90);
        hp(&mut p, 1, 3, 90, 100);
        attack_at(&mut p, 3, (55, 43), 2.);
        if both {
            attack_at(&mut p, 3, (56, 90), 27.);
        }
        p.step(3);
        assert_returning(&p, 1);
        assert!(p.slots[1].host.retreat.call_at_watch());
    }
}

#[test]
fn a_companion_at_camp_with_unknown_health_cannot_prove_survival() {
    let mut p = bound();
    show(&mut p, 1, 0, 2.);
    hp(&mut p, 1, 3, 43, 90);
    attack_at(&mut p, 3, (55, 43), 2.);
    // Missing, then visible with no group health, then confirmed alive.
    p.step(3);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    show(&mut p, 1, 2, 27.);
    p.step(4);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    hp(&mut p, 1, 5, 90, 100);
    p.step(5);
    assert_returning(&p, 1);
}

#[test]
fn a_death_in_the_gap_before_spawns_return_is_detected_by_the_new_number() {
    let mut p = bound();
    // Already admitted with names, but the old number cannot be resolved.
    assert!(
        eq_client_agent::observed_roster(&p.slots[1].host.world)
            .iter()
            .any(|row| row.name == "Tavi" && row.spawn_id.is_none())
    );
    p.event(1, 3, roles::death(90));
    show(&mut p, 1, 0, 2.);
    hp(&mut p, 1, 3, 43, 90);
    attack_at(&mut p, 3, (55, 43), 2.);
    p.step(3);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    show_as(&mut p, 1, 2, -155., RESPAWN[2], 4);
    hp(&mut p, 1, 4, RESPAWN[2], 100);
    p.step(4);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    assert!(p.slots[1].host.retreat.call_at_watch());

    // A new number is fine once the companion is already back at camp.
    move_peer(&mut p, 5, RESPAWN[2], 27.);
    p.step(5);
    assert_returning(&p, 1);
}

fn move_peer(p: &mut Party, second: u64, spawn_id: u16, y: f32) {
    p.event(
        1,
        second,
        WorldEvent::Position {
            spawn_id,
            position: WorldPosition {
                x: 1.,
                y,
                z: 4.,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
}

#[test]
fn a_second_death_on_the_walk_restarts_the_deadline() {
    let mut p = bound();
    for session in &mut p.slots {
        session.host.until = Some(p.start + Duration::from_secs(210));
    }
    show(&mut p, 1, 0, 44.);
    hp(&mut p, 1, 3, 43, 90);
    show(&mut p, 1, 2, 27.);
    hp(&mut p, 1, 3, 90, 100);
    p.event(1, 4, roles::death(90));
    p.step(4);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    show_as(&mut p, 1, 2, -248., RESPAWN[2], 5);
    hp(&mut p, 1, 5, RESPAWN[2], 100);
    move_peer(&mut p, 9, RESPAWN[2], -155.);
    p.step(9);
    assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
    p.event(1, 10, roles::death(u32::from(RESPAWN[2])));
    for second in [10, 184, 189] {
        p.step(second);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT), "{second}");
    }
    p.step(190);
    assert_returning(&p, 1);
}

#[test]
fn only_a_death_restarts_the_deadline_not_a_bar_hovering_at_zero() {
    for dies in [false, true] {
        let mut p = bound();
        for session in &mut p.slots {
            session.host.until = Some(p.start + Duration::from_secs(400));
        }
        show(&mut p, 1, 2, -155.);
        hp(&mut p, 1, 3, 90, 100);
        // Healed from zero again and again, as in a long losing fight.
        for second in (6..176).step_by(10) {
            hp(&mut p, 1, second, 90, 0);
            p.step(second);
            hp(&mut p, 1, second + 5, 90, 3);
            p.step(second + 5);
            assert_eq!(p.slots[1].host.camp_phase, Some(WAIT), "{second}");
        }
        if dies {
            p.event(1, 177, roles::death(90));
        }
        p.step(180);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        p.step(181);
        if dies {
            assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
            p.step(356);
            assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
            p.step(357);
        }
        assert_returning(&p, 1);
    }
}

#[test]
fn a_zero_bar_or_return_call_invalidates_an_unchanged_number() {
    for zero in [false, true] {
        let mut p = bound();
        show(&mut p, 1, 0, 44.);
        show(&mut p, 1, 2, -155.);
        hp(&mut p, 1, 3, 43, 100);
        hp(&mut p, 1, 3, 90, 100);
        if zero {
            hp(&mut p, 1, 4, 90, 0);
            hp(&mut p, 1, 5, 90, 100);
        } else {
            line_at(&mut p, 1, "Tavi", "ready to return", 4);
        }
        p.step(5);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT), "{zero}");
        move_peer(&mut p, 6, 90, WATCH);
        p.step(6);
        let now = p.start + Duration::from_secs(6);
        assert!(p.slots[1].host.group_line(now, false));
        if zero {
            line_at(&mut p, 1, "Tavi", "ready to return", 6);
        }
        p.step(7);
        assert_returning(&p, 1);
    }
}

#[test]
fn a_member_held_at_bind_is_waited_for_only_until_the_deadline() {
    let mut p = two_returnees();
    for session in &mut p.slots {
        session.host.until = Some(p.start + Duration::from_secs(200));
    }
    p.event(
        2,
        4,
        WorldEvent::ControlAnswer(Admitted {
            session_id: 8,
            event: ControlAnswer::Stun {
                revision: 4,
                state: StunState::Stunned,
            },
        }),
    );
    walk_back(&mut p, 1, 15, WATCH);
    hp(&mut p, 1, 15, RESPAWN[2], 100);
    let mut enemy = attacker();
    enemy.name = "a_patrol003".into();
    p.event(1, 15, WorldEvent::Spawns(vec![enemy]));
    for second in [15, 21, 180, 181] {
        p.step(second);
        let expected = if second < 181 { WAIT } else { Phase::Return };
        assert_eq!(p.slots[1].host.camp_phase, Some(expected), "{second}");
        assert_eq!(
            p.slots[2].host.camp_phase,
            Some(Phase::Defend([1., -248., 4.]))
        );
    }
}

#[test]
fn one_deadline_overrides_missing_health_a_losing_fight_and_an_unreachable_enemy() {
    for case in ["unknown", "one fighter", "unreachable"] {
        let mut p = bound();
        for session in &mut p.slots {
            session.host.until = Some(p.start + Duration::from_secs(200));
        }
        show(&mut p, 1, 0, 2.);
        if case != "unknown" {
            hp(&mut p, 1, 3, 43, 100);
            let mut npc = attacker();
            npc.name = "a_patrol002".into();
            if case == "unreachable" {
                npc.position.y = 30.;
            }
            p.event(1, 3, WorldEvent::Spawns(vec![npc]));
        }
        for second in [3, 10, 180, 181, 182] {
            p.step(second);
            let expected = if second < 181 { WAIT } else { Phase::Return };
            assert_eq!(
                p.slots[1].host.camp_phase,
                Some(expected),
                "{case} at {second}"
            );
        }
    }
}

#[test]
fn stale_motion_cannot_supply_five_seconds_of_quiet() {
    let mut p = bound();
    show(&mut p, 1, 0, 2.);
    hp(&mut p, 1, 3, 43, 100);
    let mut npc = attacker();
    npc.name = "a_patrol001".into();
    npc.position.y = 55.;
    let position = npc.position;
    p.event(1, 3, WorldEvent::Spawns(vec![npc]));
    for second in [3, 12] {
        p.event(
            1,
            second,
            WorldEvent::Position {
                spawn_id: 42,
                position,
                velocity: [0., 1., 0.],
                forward: 1.,
                turn: 0.,
            },
        );
        p.step(second);
        if second == 3 {
            p.step(11);
            assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        }
    }
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
}

#[test]
fn waking_in_another_zone_leaves_the_plan_even_at_a_planned_escape() {
    let mut p = zone_line_party();
    die(&mut p, 1, 1);
    let now = p.start + Duration::from_secs(3);
    enter_destination(&mut p, 1, now);
    p.step(3);
    assert!(!p.slots[1].host.in_run(now));
    assert!(!p.slots[1].host.retreat.gathered());
}

fn attack_at(p: &mut Party, second: u64, (enemy, victim): (u16, u16), y: f32) {
    attack_seen_by(p, 1, second, (enemy, victim), y);
}

fn attack_seen_by(p: &mut Party, slot: usize, second: u64, (enemy, victim): (u16, u16), y: f32) {
    let mut npc = attacker();
    npc.spawn_id = enemy;
    npc.position.y = y;
    p.event(slot, second, WorldEvent::Spawns(vec![npc]));
    p.swing(slot, second, enemy, victim);
}

#[test]
fn companions_attacked_at_the_watch_send_nobody_to_camp() {
    for survivor in [true, false] {
        let mut p = bound();
        let first = if survivor { ORIGINAL[0] } else { RESPAWN[0] };
        show_as(&mut p, 1, 0, if survivor { 2. } else { WATCH }, first, 3);
        show_as(&mut p, 1, 2, WATCH, RESPAWN[2], 3);
        hp(&mut p, 1, 3, first, 100);
        hp(&mut p, 1, 3, RESPAWN[2], 100);
        p.step(3);
        attack_at(&mut p, 4, (55, first), if survivor { 2. } else { WATCH });
        attack_at(&mut p, 4, (56, RESPAWN[2]), WATCH);
        p.step(4);
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT), "{survivor}");
    }
}

#[test]
fn a_person_who_is_not_essential_counts_in_the_fight_at_camp() {
    for beside in [false, true] {
        let mut p = bound();
        let members = ["Rin", "Tarin", "Tavi", "Guest"].map(String::from);
        p.event(
            1,
            3,
            WorldEvent::Group(eq_client_core::group::GroupUpdate::Members {
                leader: "Rin".into(),
                members: members.to_vec(),
            }),
        );
        let first = if beside { ORIGINAL[0] } else { RESPAWN[0] };
        show_as(&mut p, 1, 0, if beside { 2. } else { WATCH }, first, 3);
        show_as(&mut p, 1, 2, WATCH, RESPAWN[2], 3);
        let mut guest = attacker();
        guest.kind = SpawnKind::Player;
        guest.name = "Guest".into();
        guest.spawn_id = 91;
        guest.position.y = 2.;
        p.event(1, 3, WorldEvent::Spawns(vec![guest]));
        for id in [first, RESPAWN[2], 91] {
            hp(&mut p, 1, 3, id, 100);
        }
        p.step(3);
        attack_at(&mut p, 4, (55, 91), 2.);
        if beside {
            attack_at(&mut p, 4, (56, 43), 2.);
        }
        p.step(4);
        // Two camp fighters release immediately. A lone guest gets help
        // as soon as the returning agents exchange readiness.
        if beside {
            assert_returning(&p, 1);
            continue;
        }
        assert_eq!(p.slots[1].host.camp_phase, Some(WAIT));
        let now = p.start + Duration::from_secs(4);
        p.slots[1].host.group_line(now, false);
        line_at(&mut p, 1, "Rin", "ready to return", 4);
        line_at(&mut p, 1, "Tavi", "ready to return", 4);
        p.step(5);
        assert_returning(&p, 1);
    }
}

#[test]
fn a_returnee_defends_itself_before_reaching_the_watch() {
    let mut p = Party::setup(Some(&mut camp_floor()));
    die(&mut p, 1, 1);
    wake(&mut p, 1, -248.);
    p.step(3);
    assert_eq!(p.slots[1].host.camp_phase, Some(Phase::Return));
    let mut enemy = attacker();
    enemy.position.y = -248.;
    p.event(1, 4, WorldEvent::Spawns(vec![enemy]));
    p.swing(1, 4, 42, 9);
    p.step(4);
    let host = &p.slots[1].host;
    assert_eq!(host.camp_phase, Some(Phase::Defend([1., -248., 4.])));
    assert!(
        host.camp_member(p.start + Duration::from_secs(4))
            .unwrap()
            .fighting
    );
}
