//! Drive the coordinator with received melee events and local spawn identities.
use super::*;
use crate::{run::camp::Pull, session::Session};

#[path = "cover.rs"]
mod cover;
#[path = "gate.rs"]
mod gate;
#[path = "handover.rs"]
mod handover;
#[path = "person.rs"]
mod person;
#[path = "player_roles.rs"]
mod player_roles;
#[path = "ranged.rs"]
mod ranged;
#[path = "retreat.rs"]
mod retreat;
#[path = "roles.rs"]
mod roles;
#[path = "walk_up.rs"]
mod walk_up;

struct Party {
    // Keep the command channels open while exercising the real walker.
    sent: Vec<std::sync::mpsc::Receiver<ClientCommand>>,
    sighting: Option<eq_client_agent::AgentObservation>,
    slots: Vec<Session>,
    plan: Plan,
    pull: Pull,
    output: Output,
    start: Instant,
}

// The same characters have distinct local spawn identities on each client.
fn add_party(rig: &mut Rig, slot: u32, walking: bool, puller_class: u8) {
    let names = ["Rin", "Tarin", "Tavi"].map(String::from);
    rig.host.group.as_mut().unwrap().agents = names.to_vec();
    add_members(rig, slot, walking, puller_class, names);
}

fn add_members(rig: &mut Rig, slot: u32, walking: bool, puller_class: u8, names: [String; 3]) {
    rig.receive(ClientEvent::World(WorldEvent::Group(
        eq_client_core::group::GroupUpdate::Members {
            leader: names[0].clone(),
            members: names.to_vec(),
        },
    )));
    for (index, (id, name)) in [43, 44, 90].into_iter().zip(names).enumerate() {
        if index + 1 == slot as usize {
            continue;
        }
        let mut friend = attacker();
        friend.spawn_id = id;
        if id == 43 {
            friend.class = Some(puller_class);
        }
        friend.kind = SpawnKind::Player;
        friend.name = name;
        if id == 43 && !walking {
            friend.position.y = -60.;
        }
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![friend])));
    }
}

#[test]
fn a_three_way_split_waits_for_two_departures_and_records_the_return() {
    for missing in [false, true] {
        check_split_record(missing);
    }
}

fn check_split_record(missing: bool) {
    let mut p = person::with_puller(7);
    let dir = tempfile::tempdir().unwrap();
    let host = &mut p.slots[0].host;
    host.options.record_trajectories = Some(dir.path().join("split"));
    host.open_actions(
        p.start,
        host.world.session_id().unwrap(),
        &crate::host::journal::Members::default(),
    )
    .unwrap();
    assert!(matches!(p.tick(0), Phase::WalkOut(_)));
    p.walk_to(1, 27., 55.);
    assert!(matches!(p.tick(1), Phase::Tag(42, _)));
    let mut add = attacker();
    add.spawn_id = 46;
    p.event(0, 2, WorldEvent::Spawns(vec![add]));
    for id in [42, 45, 46] {
        handover::put(&mut p, 2, id, 55., 0.);
        p.swing(0, 2, id, 9);
    }
    p.tick(2);
    assert!(p.slots[0].host.splitting());
    // The last step was answered at second one. Wait through the
    // stationary update before the session can report a held feign.
    assert!(
        !p.sent[0]
            .try_iter()
            .any(|c| matches!(c, ClientCommand::Skill(_)))
    );
    p.tick(3);
    assert!(
        p.sent[0]
            .try_iter()
            .any(|c| matches!(c, ClientCommand::Skill(_)))
    );
    p.event(
        0,
        3,
        WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Lying,
        },
    );
    for (second, id) in [(4, 45), (5, 46)] {
        handover::put(&mut p, second, id, 110., 0.);
        let now = p.start + Duration::from_secs(second);
        p.slots[0].host.split_tick(now);
        assert_eq!(
            p.sent[0]
                .try_iter()
                .any(|c| matches!(c, ClientCommand::Posture(_))),
            second == 5
        );
    }
    if missing {
        p.event(0, 6, WorldEvent::Despawn(42));
    }
    p.event(
        0,
        6,
        WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Standing,
        },
    );
    assert!(!p.slots[0].host.holding_still());
    p.event(0, 6, WorldEvent::FeignHeld(false)); // No duplicate stood row.
    p.swing(0, 7, 42, 9);
    p.swing(0, 8, 42, 9);
    p.slots[0]
        .host
        .finish_actions(p.start + Duration::from_secs(9))
        .unwrap();
    let lines =
        std::fs::read_to_string(dir.path().join("split.slot-1.class-actions-v1.jsonl")).unwrap();
    let events: Vec<_> = lines
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["event"]["feign"].is_string())
        .collect();
    assert_eq!(events.len(), if missing { 4 } else { 5 }, "{events:?}");
    assert_eq!(events[0]["event"]["before"].as_array().unwrap().len(), 3);
    for (i, id) in [(1, 45), (2, 46)] {
        assert_eq!(events[i]["event"]["feign"], "moved_away");
        assert_eq!(events[i]["event"]["actor"][0], id);
    }
    assert_eq!(events[3]["event"]["feign"], "stood");
    assert_eq!(events[3]["event"]["roll"], "unknown");
    if missing {
        assert_eq!(events[3]["event"]["unknown"][0][0], 42);
        assert_eq!(events[3]["event"]["stayed"], serde_json::json!([]));
        return;
    }
    assert_eq!(events[3]["event"]["stayed"][0][0], 42);
    assert_eq!(events[4]["event"]["feign"], "attacked_again");
    assert_eq!(events[4]["event"]["actor"][0], 42);
}

#[test]
fn feign_waits_for_six_attackers_for_up_to_thirty_seconds() {
    let mut p = person::with_puller(7);
    for id in 46..=49 {
        let mut add = attacker();
        add.spawn_id = id;
        p.event(0, 1, WorldEvent::Spawns(vec![add]));
    }
    for id in [42, 45, 46, 47, 48, 49] {
        p.swing(0, 1, id, 9);
    }
    let now = p.start + Duration::from_secs(1);
    p.slots[0].host.consider_split(true, true, now);
    assert!(
        p.sent[0]
            .try_iter()
            .any(|c| matches!(c, ClientCommand::Skill(_)))
    );
    p.event(0, 1, WorldEvent::FeignHeld(true));
    p.swing(0, 2, 42, 9); // A miss does not break the wait.
    for age in [1, 6, 9, 29, 30] {
        p.slots[0].host.split_tick(now + Duration::from_secs(age));
        assert_eq!(
            p.sent[0]
                .try_iter()
                .any(|c| matches!(c, ClientCommand::Posture(_))),
            age == 30
        );
    }
}

#[test]
fn feign_ends_on_a_hit_to_the_monk() {
    let mut p = person::with_puller(7);
    for id in [42, 45] {
        p.swing(0, 1, id, 9);
    }
    let now = p.start + Duration::from_secs(1);
    p.slots[0].host.consider_split(true, true, now);
    p.event(0, 1, WorldEvent::FeignHeld(true));
    for target_id in [44, 9] {
        p.event(
            0,
            2,
            WorldEvent::Damage(Damage {
                source_id: 42,
                target_id,
                kind: 4,
                spell_id: None,
                outcome: DamageOutcome::Hit(1),
                push: None,
            }),
        );
        p.slots[0].host.split_tick(now + Duration::from_secs(1));
        assert_eq!(
            p.sent[0]
                .try_iter()
                .any(|c| matches!(c, ClientCommand::Posture(_))),
            target_id == 9
        );
    }
}

#[test]
fn the_returning_monk_only_feigns_on_a_multiple_pull_and_stands_on_own_failure() {
    let mut p = person::with_puller(7);
    let now = p.start + Duration::from_secs(1);
    p.swing(0, 1, 42, 9);
    p.slots[0].host.consider_split(true, true, now);
    assert!(!p.slots[0].host.splitting());
    p.swing(0, 1, 45, 9);
    p.slots[0].host.consider_split(true, false, now);
    assert!(!p.slots[0].host.splitting());
    p.slots[0].host.consider_split(true, true, now);
    assert!(p.slots[0].host.splitting());
    assert!(
        p.sent[0]
            .try_iter()
            .any(|c| matches!(c, ClientCommand::Skill(_)))
    );
    // The named failure can arrive even before the posture update.
    let host = &mut p.slots[0].host;
    for name in ["Tavi", "Rin"] {
        host.apply(
            &WorldUpdate::ServerMessage {
                string_id: 1456,
                arguments: vec![name.into()],
                message_type: None,
            },
            now,
            &mut p.output,
        );
        host.split_tick(now);
        assert_eq!(
            p.sent[0]
                .try_iter()
                .any(|c| matches!(c, ClientCommand::Posture(_))),
            name == "Rin"
        );
    }
    p.event(0, 2, WorldEvent::FeignHeld(false));
    assert!(!p.slots[0].host.splitting());
}

impl Party {
    fn tagged() -> Self {
        Self::setup(None)
    }

    fn setup(cache: Option<&mut ZoneCache>) -> Self {
        Self::with_plan(cache, planned(), &[2], 1)
    }

    fn with_plan(
        cache: Option<&mut ZoneCache>,
        args: Args,
        trained: &[u32],
        puller_class: u8,
    ) -> Self {
        Self::with_scene(cache, args, trained, puller_class, Vec::new())
    }

    fn with_scene(
        cache: Option<&mut ZoneCache>,
        args: Args,
        trained: &[u32],
        puller_class: u8,
        mut extra: Vec<SpawnState>,
    ) -> Self {
        let walking = cache.is_some();
        let mut rigs = Vec::new();
        for launch in args.clients(group::roster_field).unwrap() {
            let mut rig = Rig::for_slot(launch.slot, launch.options, 64);
            rig.host.group = launch.group;
            rig.host.duration = Duration::from_secs(90);
            admit_beside(&mut rig, |me, enemy| {
                me.name = ["Rin", "Tarin", "Tavi"][launch.slot as usize - 1].into();
                if launch.slot == 1 {
                    me.class = Some(puller_class.into());
                }
                if trained.contains(&launch.slot) {
                    let mut skills = vec![0; 80];
                    skills[usize::try_from(eq_client_agent::Ability::Taunt.skill()).unwrap()] = 50;
                    if me.class == Some(7) {
                        skills[usize::try_from(eq_client_agent::Ability::FeignDeath.skill())
                            .unwrap()] = 50;
                    }
                    me.skills = Some(skills);
                }
                me.position.x = 1.;
                me.position.y = if launch.slot == 1 { -60. } else { 2. };
                enemy.position.y = -60.;
                if walking {
                    me.position.y = 2.;
                    enemy.name = "a_patrol001".into();
                    enemy.position.x = 30.;
                    enemy.position.y = 60.;
                }
            });
            let mut add = attacker();
            add.spawn_id = 45;
            add.position.y = -80.;
            rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![add])));
            add_party(&mut rig, launch.slot, walking, puller_class);
            rigs.push(rig);
        }
        let mut start = rigs.last().unwrap().now;
        let mut sighting = None;
        if let Some(cache) = cache {
            for rig in &mut rigs {
                rig.now = start;
                rig.host.start_group_run(start, &mut rig.output);
                if rig.host.slot == 1 {
                    rig.host.sight.watch();
                    if !extra.is_empty() {
                        rig.receive(ClientEvent::World(WorldEvent::Spawns(std::mem::take(
                            &mut extra,
                        ))));
                    }
                }
                let step = sample(args.camp_plan.as_ref().unwrap(), rig, cache, 0);
                if rig.host.slot == 1 {
                    sighting = Some(step.obs);
                }
            }
            start += Duration::from_millis(50);
        }
        let (slots, sent) = rigs
            .into_iter()
            .map(|mut rig| {
                if !walking {
                    rig.host.start_group_run(start, &mut rig.output);
                }
                (Session::offline(rig.host), rig.sent)
            })
            .unzip();
        let mut party = Self {
            sent,
            sighting,
            slots,
            plan: args.camp_plan.unwrap(),
            pull: Pull::default(),
            output: Output::default(),
            start,
        };
        if !walking {
            party.pull.tracks[0].tag =
                Some((42, party.slots[0].host.world.spawn(42).unwrap().revision));
        }
        party
    }

    fn event(&mut self, index: usize, second: u64, event: WorldEvent) {
        if index == 0 {
            match &event {
                WorldEvent::MotionAnswer(Admitted {
                    event: MotionAnswer::Sent { position, .. },
                    ..
                }) => {
                    self.relay(second, || WorldEvent::Position {
                        spawn_id: 43,
                        position: *position,
                        velocity: [0.; 3],
                        forward: 0.,
                        turn: 0.,
                    });
                }
                WorldEvent::HealthPercent {
                    spawn_id: 9,
                    percent,
                } => {
                    self.relay(second, || WorldEvent::HealthPercent {
                        spawn_id: 43,
                        percent: *percent,
                    });
                }
                WorldEvent::Death(death) if death.spawn_id == 9 => {
                    self.relay(second, || WorldEvent::Despawn(43));
                }
                _ => {}
            }
        }
        if index == 1
            && let WorldEvent::Death(death) = &event
            && death.spawn_id == 9
        {
            for other in [0, 2] {
                let mut death = death.clone();
                death.spawn_id = 44;
                death.corpse_id = 44;
                self.event(other, second, WorldEvent::Death(death));
            }
        }
        let now = self.start + Duration::from_secs(second);
        self.slots[index]
            .host
            .receive(ClientEvent::World(event), now, &mut self.output);
    }

    fn relay(&mut self, second: u64, event: impl Fn() -> WorldEvent) {
        for slot in 1..self.slots.len() {
            self.event(slot, second, event());
        }
    }

    fn swing(&mut self, slot: usize, second: u64, source_id: u16, target_id: u16) {
        if slot == 1 && source_id == 9 {
            for i in [0, 2] {
                self.swing(i, second, 44, target_id);
            }
        }
        self.event(
            slot,
            second,
            WorldEvent::Damage(Damage {
                source_id,
                target_id,
                kind: 4,
                spell_id: None,
                outcome: DamageOutcome::Miss,
                push: None,
            }),
        );
    }

    fn incoming(&mut self, second: u64, id: u16) {
        for (slot, target) in [9, 43, 43].into_iter().enumerate() {
            self.swing(slot, second, id, target);
        }
    }

    fn snapshot(&mut self, second: u64) -> Vec<bool> {
        let now = self.start + Duration::from_secs(second);
        self.pull.apply(&self.plan, &mut self.slots, now);
        self.slots
            .iter()
            .filter_map(|s| s.host.camp_member(now).map(|m| m.fighting))
            .collect()
    }

    fn arrive(&mut self, second: u64, id: u16) {
        for slot in 0..self.slots.len() {
            self.event(
                slot,
                second,
                WorldEvent::Position {
                    spawn_id: id,
                    position: WorldPosition {
                        x: 1.,
                        y: 2.,
                        z: 4.,
                        heading: 0.,
                    },
                    velocity: [0.; 3],
                    forward: 0.,
                    turn: 0.,
                },
            );
        }
    }
}

#[test]
fn hold_precedes_the_phase_decision_and_a_missed_tank_swing_releases_only_that_enemy() {
    let mut party = Party::tagged();
    party.incoming(0, 42);
    assert_eq!(party.snapshot(0), [false; 3]);
    let orders = party
        .plan
        .coordinate(party.slots.iter().map(|s| &s.host), party.start)
        .unwrap();
    assert_eq!(orders.change(1), Some(Phase::Return));
    assert_eq!(orders.change(2), Some(Phase::Hold));
    party.incoming(1, 45);
    assert_eq!(party.snapshot(1), [false; 3]);
    party.arrive(2, 42);
    assert_eq!(party.snapshot(2), [false, true, false]);
    party.swing(1, 3, 9, 45);
    assert_eq!(party.snapshot(3), [false, true, false]);
    party.swing(1, 4, 9, 42);
    assert_eq!(party.snapshot(4), [true; 3]);
    // The first opponent's contact has expired. The add remains held.
    party.incoming(5, 45);
    party.arrive(5, 45);
    // The puller is still on the way, so report progress before the stall limit.
    party.event(
        0,
        5,
        WorldEvent::MotionAnswer(Admitted {
            session_id: 7,
            event: MotionAnswer::Sent {
                created: party.start + Duration::from_secs(5),
                position: WorldPosition {
                    y: -50.,
                    x: 1.,
                    z: 4.,
                    heading: 0.,
                },
                refused: None,
            },
        }),
    );
    assert_eq!(party.snapshot(5), [false, true, false]);
    assert_eq!(party.snapshot(9), [true; 3]);
}

#[test]
fn a_missing_tank_skips_the_wait_and_a_dead_puller_ends_the_pull() {
    let mut party = Party::tagged();
    party.incoming(0, 42);
    assert_eq!(party.snapshot(0), [false; 3]);
    for i in [0, 2] {
        party.event(i, 1, WorldEvent::Despawn(44));
    }
    party.slots.remove(1);
    party.arrive(1, 42);
    assert_eq!(party.snapshot(1), [true; 2]);

    let mut party = Party::tagged();
    party.incoming(0, 42);
    assert_eq!(party.snapshot(0), [false; 3]);
    party.event(
        0,
        1,
        WorldEvent::Death(eq_client_core::Death {
            spawn_id: 9,
            killer_id: 42,
            corpse_id: 9,
            bind_zone_id: 0,
            killing_blow: None,
            corpse_name: None,
        }),
    );
    // Nobody runs out to it. Its next blow then concerns everyone at once.
    assert_eq!(party.snapshot(1), [false; 2]);
    party.swing(1, 2, 42, 9);
    party.swing(2, 2, 42, 44);
    assert!(party.snapshot(2)[1]);
}

#[test]
fn an_attacked_helper_defends_immediately_and_the_tank_can_take_over() {
    let mut party = Party::tagged();
    party.incoming(0, 42);
    assert_eq!(party.snapshot(0), [false; 3]);
    party.swing(2, 1, 42, 9);
    party.swing(1, 1, 42, 90);
    assert_eq!(party.snapshot(1), [false, true, true]);
}

fn feigning_party(at: u16) -> Party {
    let mut p = Party::with_plan(Some(&mut camp_floor()), planned(), &[1, 2], 7);
    p.walk_to(0, 1., -70.);
    p.pull.tracks[0].tag = Some((42, p.slots[0].host.world.spawn(42).unwrap().revision));
    for slot in 0..3 {
        let mut add = attacker();
        add.spawn_id = 46;
        p.event(slot, 0, WorldEvent::Spawns(vec![add]));
    }
    for id in [42, 45, 46] {
        handover::put(&mut p, 0, id, -70., 0.);
        p.incoming(0, id);
    }
    assert_eq!(p.snapshot(0), [false; 3]);
    for step in (4..at).step_by(4) {
        let second = u64::from(step);
        p.walk_to(second, 1., -70. + f32::from(step / 2));
        p.incoming(second, 42);
        assert_eq!(p.snapshot(second), [false; 3]);
    }
    let at = u64::from(at);
    // A blow earlier in the same beat preceded the feign.
    hit_monk(&mut p, Duration::from_secs(at));
    p.incoming(at, 45);
    p.incoming(at, 46);
    // Press strictly after the last movement tick. Shift subsequent events
    // too so the blows at 999 ms and 1,000 ms still straddle the grace limit.
    p.start += Duration::from_millis(1);
    let now = p.start + Duration::from_secs(at);
    p.slots[0].host.consider_split(true, true, now);
    assert!(
        p.sent[0]
            .try_iter()
            .any(|c| matches!(c, ClientCommand::Skill(_)))
    );
    p.event(
        0,
        at,
        WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Lying,
        },
    );
    p.relay(at, || WorldEvent::Posture {
        spawn_id: 43,
        posture: PostureState::Lying,
    });
    assert_eq!(p.snapshot(at), [false; 3]);
    p
}

#[test]
fn a_feigning_monk_and_the_camp_hold_three_attackers_even_at_low_health() {
    let mut p = feigning_party(1);
    p.event(
        0,
        2,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 29,
        },
    );
    for second in [2, 6, 21, 33, 34] {
        for id in [42, 45, 46] {
            p.incoming(second, id);
        }
        assert_eq!(p.snapshot(second), [second == 34; 3], "at {second}");
    }
}

fn hit_monk(p: &mut Party, elapsed: Duration) {
    for (slot, target_id) in [(0, 9), (1, 43)] {
        p.slots[slot].host.receive(
            ClientEvent::World(WorldEvent::Damage(Damage {
                source_id: 42,
                target_id,
                kind: 4,
                spell_id: None,
                outcome: DamageOutcome::Hit(1),
                push: None,
            })),
            p.start + elapsed,
            &mut p.output,
        );
    }
}

#[test]
fn a_hit_during_feign_releases_the_pull_only_where_seen() {
    let mut p = feigning_party(1);
    p.incoming(2, 45);
    // Exactly one second after the press, the monk counts the blow too.
    hit_monk(&mut p, Duration::from_secs(2));
    p.event(0, 2, WorldEvent::FeignHeld(false));
    assert_eq!(p.snapshot(2), [true, true, false]);
}

fn spell_tick_on_monk(target_id: u16) -> WorldEvent {
    WorldEvent::Damage(Damage {
        source_id: 42,
        target_id,
        kind: 4,
        spell_id: Some(73),
        outcome: DamageOutcome::Hit(1),
        push: None,
    })
}

#[test]
fn spell_ticks_do_not_make_the_monk_stand_or_abandon_the_pull() {
    let mut p = feigning_party(1);
    for second in [3, 9] {
        p.incoming(second, 45);
        p.event(0, second, spell_tick_on_monk(9));
        p.slots[0]
            .host
            .split_tick(p.start + Duration::from_secs(second));
        assert!(
            !p.sent[0]
                .try_iter()
                .any(|c| matches!(c, ClientCommand::Posture(_)))
        );
        assert_eq!(p.snapshot(second), [false; 3]);
    }
}

#[test]
fn members_ignore_spell_ticks_on_the_prone_monk_but_release_on_a_blow() {
    let mut p = feigning_party(1);
    for second in [3, 9] {
        p.incoming(second, 45);
        p.relay(second, || spell_tick_on_monk(43));
        assert_eq!(p.snapshot(second), [false; 3]);
    }
    p.incoming(10, 45);
    hit_monk(&mut p, Duration::from_secs(10));
    assert_eq!(p.snapshot(10), [true, true, false]);
}

#[test]
fn only_the_monk_ignores_a_blow_in_the_first_second_after_pressing() {
    let mut p = feigning_party(1);
    // At 999 ms after the press only the monk still has grace. The tank
    // has seen the lying posture from the server. The helper sees no hit.
    hit_monk(&mut p, Duration::from_millis(1999));
    p.event(
        0,
        2,
        WorldEvent::Posture {
            spawn_id: 44,
            posture: PostureState::Standing,
        },
    );
    for second in [2, 4, 21] {
        p.incoming(second, 45);
        assert_eq!(p.snapshot(second), [false, true, false]);
        p.slots[0]
            .host
            .split_tick(p.start + Duration::from_secs(second));
        assert!(p.slots[0].host.splitting());
        assert!(p.slots[0].host.holding_still());
        assert!(
            !p.sent[0]
                .try_iter()
                .any(|c| matches!(c, ClientCommand::Posture(_)))
        );
    }
    p.event(0, 22, WorldEvent::FeignHeld(true));
    p.event(
        0,
        22,
        WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Standing,
        },
    );
    assert!(!p.slots[0].host.splitting());
    assert!(!p.slots[0].host.holding_still());
}

#[test]
fn death_clears_a_lying_monk_without_waiting_for_a_stand() {
    let mut p = feigning_party(1);
    p.event(0, 2, roles::death(9));
    assert!(!p.slots[0].host.splitting());
    assert!(!p.slots[0].host.holding_still());
}

#[test]
fn standing_after_feign_resumes_the_return_with_the_remaining_attacker() {
    let mut p = feigning_party(1);
    for second in [6, 21] {
        for id in [42, 45, 46] {
            p.incoming(second, id);
        }
        assert_eq!(p.snapshot(second), [false; 3]);
    }
    p.step(21);
    for slot in [1, 2] {
        let step = handover::decision(&mut p, slot, 21);
        let intent = HeuristicMeleePolicy::default().decide(&step);
        assert_ne!(intent.combat.auto_attack, Some(true));
        assert_eq!(intent.combat.ability, None);
        assert!(!matches!(
            intent.locomotion,
            LocomotionIntent::StickTarget { .. }
        ));
    }
    for slot in 0..3 {
        for id in [45, 46] {
            p.event(slot, 22, WorldEvent::Despawn(id));
        }
    }
    p.event(0, 22, WorldEvent::FeignHeld(false));
    p.relay(22, || WorldEvent::Posture {
        spawn_id: 43,
        posture: PostureState::Standing,
    });
    p.incoming(22, 42);
    assert_eq!(p.snapshot(22), [false; 3]);
    p.walk_to(23, 1., -40.);
    p.incoming(23, 42);
    assert_eq!(p.snapshot(23), [false; 3]);
    p.arrive(24, 42);
    assert_eq!(p.snapshot(24), [false, true, false]);
}

#[test]
fn creatures_that_left_do_not_cut_the_next_pull_short() {
    let mut p = feigning_party(1);
    for id in [42, 45, 46] {
        p.incoming(21, id);
    }
    assert_eq!(p.snapshot(21), [false; 3]);
    for id in [45, 46] {
        handover::put(&mut p, 22, id, -170., 0.);
    }
    p.event(0, 22, WorldEvent::FeignHeld(false));
    p.relay(22, || WorldEvent::Posture {
        spawn_id: 43,
        posture: PostureState::Standing,
    });
    p.incoming(22, 42);
    assert_eq!(p.snapshot(22), [false; 3]);
    p.walk_to(28, 1., 2.);
    p.arrive(28, 42);
    p.incoming(28, 42);
    assert_eq!(p.snapshot(28), [false, true, false]);
    for slot in 0..3 {
        p.event(slot, 40, WorldEvent::Despawn(42));
    }
    assert_eq!(p.snapshot(40), [false; 3]);
    // The first pull's sixty seconds, plus the pause, would end at 81.
    p.walk_to(50, 1., -150.);
    p.pull.tracks[0].tag = Some((45, p.slots[0].host.world.spawn(45).unwrap().revision));
    for step in 0..=35_u16 {
        let second = 50 + u64::from(step);
        let y = -150. + f32::from(step) * 3.;
        p.walk_to(second, 1., y);
        handover::put(&mut p, second, 45, y - 5., 0.);
        p.incoming(second, 45);
        assert_eq!(p.snapshot(second), [false; 3], "at {second}");
    }
}

#[test]
fn standing_after_feign_leaves_only_the_unused_stall_time() {
    let mut p = feigning_party(3);
    p.event(0, 23, WorldEvent::FeignHeld(false));
    p.relay(23, || WorldEvent::Posture {
        spawn_id: 43,
        posture: PostureState::Standing,
    });
    for second in 23..=25 {
        p.incoming(second, 42);
        assert_eq!(p.snapshot(second), [second == 25; 3], "at {second}");
    }
}

#[test]
fn feign_pauses_but_does_not_restart_the_sixty_second_limit() {
    let mut p = feigning_party(57);
    p.incoming(77, 42);
    assert_eq!(p.snapshot(77), [false; 3]);
    p.event(0, 78, WorldEvent::FeignHeld(false));
    p.relay(78, || WorldEvent::Posture {
        spawn_id: 43,
        posture: PostureState::Standing,
    });
    for second in 78..=81 {
        p.walk_to(second, 1., if second < 80 { -38. } else { -34. });
        p.incoming(second, 42);
        assert_eq!(p.snapshot(second), [second == 81; 3], "at {second}");
    }
}

#[test]
fn low_health_stall_and_loss_of_the_puller_end_the_hold() {
    let mut party = Party::tagged();
    party.incoming(0, 42);
    party.event(
        0,
        0,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 30,
        },
    );
    assert_eq!(party.snapshot(0), [false; 3]);
    party.event(
        0,
        1,
        WorldEvent::HealthPercent {
            spawn_id: 9,
            percent: 29,
        },
    );
    assert_eq!(party.snapshot(1), [true; 3]);

    let mut party = Party::tagged();
    party.incoming(0, 42);
    assert_eq!(party.snapshot(0), [false; 3]);
    party.incoming(4, 42);
    assert_eq!(party.snapshot(4), [false; 3]);
    assert_eq!(party.snapshot(5), [true; 3]);

    let mut party = Party::tagged();
    party.incoming(0, 42);
    assert_eq!(party.snapshot(0), [false; 3]);
    party.relay(1, || WorldEvent::Despawn(43));
    party.slots.remove(0);
    assert_eq!(party.snapshot(1), [false; 2]);
    party.swing(0, 2, 42, 9);
    party.swing(1, 2, 42, 44);
    assert_eq!(party.snapshot(2), [true; 2]);
}

#[test]
fn even_a_moving_puller_loses_the_hold_at_sixty_seconds() {
    let mut party = Party::tagged();
    for step in 0..=15_u16 {
        let second = u64::from(step) * 4;
        party.event(
            0,
            second,
            motion(MotionAnswer::Sent {
                created: party.start + Duration::from_secs(second),
                position: WorldPosition {
                    y: -60. + f32::from(step),
                    x: 1.,
                    z: 4.,
                    heading: 0.,
                },
                refused: None,
            }),
        );
        party.incoming(second, 42);
        assert_eq!(party.snapshot(second), [second == 60; 3]);
    }
}

#[test]
fn a_puller_already_at_the_anchor_waits_for_a_slower_creature() {
    let mut party = Party::tagged();
    party.incoming(0, 42);
    assert_eq!(party.snapshot(0), [false; 3]);
    party.incoming(2, 42);
    party.event(
        0,
        3,
        motion(MotionAnswer::Sent {
            created: party.start + Duration::from_secs(3),
            position: WorldPosition {
                y: 2.,
                x: 1.,
                z: 4.,
                heading: 0.,
            },
            refused: None,
        }),
    );
    // Standing at the anchor is no stall: the handover still comes.
    for second in 3..=9 {
        assert_eq!(party.snapshot(second), [false; 3], "{second}");
    }
    party.arrive(10, 42);
    party.incoming(10, 42);
    assert_eq!(party.snapshot(10), [false, true, false]);
    party.swing(1, 11, 9, 42);
    assert_eq!(party.snapshot(11), [true; 3]);
}

#[test]
fn only_local_sight_opens_the_hold_without_a_tag_or_chat() {
    let mut party = Party::tagged();
    party.pull.tracks[0].tag = None;
    party.incoming(0, 42);
    // The helper sees both in camp. Only the tank sees a distant pull.
    party.event(
        2,
        0,
        WorldEvent::Position {
            spawn_id: 43,
            position: WorldPosition {
                x: 1.,
                y: 2.,
                z: 4.,
                heading: 0.,
            },
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    let mut near = party.slots[2].host.world.spawn(42).unwrap().state.position;
    near.y = 2.;
    party.event(
        2,
        0,
        WorldEvent::Position {
            spawn_id: 42,
            position: near,
            velocity: [0.; 3],
            forward: 0.,
            turn: 0.,
        },
    );
    assert_eq!(party.snapshot(0), [true, false, true]);
}

#[test]
fn a_tank_swing_only_releases_a_helper_that_saw_it() {
    let mut party = Party::tagged();
    party.incoming(0, 42);
    assert_eq!(party.snapshot(0), [false; 3]);
    party.arrive(1, 42);
    // Only the puller sees this swing.
    party.swing(0, 1, 44, 42);
    assert_eq!(party.snapshot(1), [true, true, false]);
    party.swing(2, 2, 44, 42);
    assert_eq!(party.snapshot(2), [true; 3]);
}

#[test]
fn observers_keep_the_hold_on_an_eight_second_detour_away_from_camp() {
    let mut party = Party::tagged();
    // No shared tag or route. Each observer sees only the player and the blows.
    party.pull.tracks[0].tag = None;
    for second in 0..=8_u16 {
        let t = u64::from(second);
        party.walk_to(t, 1., -60. - f32::from(second));
        party.incoming(t, 42);
        assert_eq!(party.snapshot(t), [true, false, false], "detour at {t}");
    }
    for (t, y) in [(9, -45.), (10, -22.), (11, 2.)] {
        party.walk_to(t, 1., y);
        party.incoming(t, 42);
        assert_eq!(party.snapshot(t), [true, false, false], "home at {t}");
    }
    party.arrive(12, 42);
    assert_eq!(party.snapshot(12), [true, true, false]);
}

#[test]
fn observers_release_after_five_stationary_seconds_even_under_attack() {
    let mut party = Party::tagged();
    party.pull.tracks[0].tag = None;
    for t in 0..=6 {
        party.incoming(t, 42);
        assert_eq!(
            party.snapshot(t),
            [true, t >= 5, t >= 5],
            "stationary at {t}"
        );
    }
}

#[test]
fn a_shot_creature_that_first_strikes_at_camp_still_waits_for_the_tank() {
    let mut party = Party::tagged();
    assert_eq!(party.snapshot(0), [false; 3]);
    // The puller outran it, so nobody has seen a blow on the way.
    party.walk_to(1, 1., 2.);
    party.arrive(1, 42);
    party.incoming(1, 42);
    assert_eq!(party.snapshot(1), [false, true, false]);
    party.incoming(4, 42);
    assert_eq!(party.snapshot(4), [false, true, false]);
    party.incoming(5, 42);
    assert_eq!(party.snapshot(5), [true; 3]);

    let mut party = Party::tagged();
    assert_eq!(party.snapshot(0), [false; 3]);
    party.walk_to(1, 1., 2.);
    party.arrive(1, 42);
    party.incoming(1, 42);
    party.swing(1, 2, 9, 42);
    assert_eq!(party.snapshot(2), [true; 3]);
}

#[test]
fn a_runner_that_turns_on_the_puller_outside_is_no_new_pull() {
    let mut party = Party::tagged();
    party.pull.tracks[0].tag = None;
    // The whole group has fought it at camp before it ran.
    party.arrive(0, 42);
    party.swing(1, 0, 9, 42);
    party.swing(2, 0, 9, 42);
    party.snapshot(0);
    party.walk_to(8, 1., -60.);
    party.incoming(8, 42);
    assert_eq!(party.snapshot(8), [true; 3]);
}
