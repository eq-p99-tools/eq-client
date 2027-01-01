//! Exercise the built-in policy through the host and its posture outbox.
use super::*;
use eq_client_core::{
    ItemHitPoints,
    alternate_advancement::{AdvancementAnswer, Update},
};

pub(super) struct Cleric {
    pub(super) rig: Rig,
    pub(super) floor: ZoneCache,
    maximum: u32,
}

impl Cleric {
    pub(super) fn seated() -> Self {
        let mut rig = Rig::new(
            64,
            &[
                "--policy",
                "heuristic",
                "--eq-dir",
                "fixture",
                "--goal",
                "hold-camp:1,2,4,30,solo",
            ],
        );
        rig.host.motion.spells = spells::Spells::heal();
        admit_with(
            &mut rig,
            &[Capability::Casting, Capability::Abilities],
            |me, enemy| {
                me.class = Some(2);
                me.level = 20;
                me.base_attributes.as_mut().unwrap().wisdom = 100;
                me.intoxication = Some(0);
                me.memorized_spells[1] = Some(73);
                me.memorized_spells[2] = Some(75);
                enemy.position.y = 60.;
            },
        );
        for event in [
            WorldEvent::AdvancementAnswer(Admitted {
                session_id: 7,
                event: AdvancementAnswer::Updated {
                    updates: vec![Update::Selections(Some(vec![]))],
                },
            }),
            WorldEvent::HitPoints {
                spawn_id: 9,
                current: 100,
                maximum: 100,
                items: ItemHitPoints::LeftOutOfCurrent,
            },
        ] {
            rig.receive(ClientEvent::World(event));
        }
        let limit =
            eq_client_movement::attributes::maxima(&rig.host.world, &rig.host.motion.spells)
                .unwrap();
        assert!(limit.known && limit.mana > 30);
        rig.receive(ClientEvent::World(WorldEvent::Mana(limit.mana * 3 / 4)));
        rig.host.start_group_run(rig.now, &mut rig.output);
        rig.host.configure_healer(vec![60], None);
        rig.host.bind(rig.now, &mut rig.output, Some(Phase::Hold));
        let mut floor = camp_floor();
        rig.host.prepare(Some(&mut floor), rig.now, &mut rig.output);
        acknowledge_speed(&mut rig, true);
        let mut cleric = Self {
            rig,
            floor,
            maximum: limit.mana,
        };
        assert_eq!(cleric.beat(), Some(Posture::Sitting));
        assert!(matches!(
            cleric.rig.host.controller.as_ref().unwrap().goal(),
            GoalDirective::HoldCamp { .. }
        ));
        cleric.rig.receive(ClientEvent::World(WorldEvent::Posture {
            spawn_id: 9,
            posture: PostureState::Sitting,
        }));
        cleric
    }

    fn beat(&mut self) -> Option<Posture> {
        let rig = &mut self.rig;
        rig.now += Duration::from_millis(250);
        rig.host.motion.test_clock(rig.now);
        rig.host
            .prepare(Some(&mut self.floor), rig.now, &mut rig.output);
        let _ = rig.host.decide(rig.now, None, &mut rig.output);
        rig.sent.try_iter().find_map(requested)
    }
}

pub(super) fn requested(cmd: ClientCommand) -> Option<Posture> {
    let ClientCommand::Posture(cmd) = cmd else {
        return None;
    };
    let PostureCommand::Set { posture, .. } = cmd.command else {
        return None;
    };
    Some(posture)
}

#[test]
fn a_cleric_stays_seated_past_the_ready_mark_until_full() {
    let mut cleric = Cleric::seated();
    cleric
        .rig
        .receive(ClientEvent::World(WorldEvent::Mana(cleric.maximum - 1)));
    assert_eq!(cleric.beat(), None);
    cleric
        .rig
        .receive(ClientEvent::World(WorldEvent::Mana(cleric.maximum)));
    assert_eq!(cleric.beat(), Some(Posture::Standing));
}

#[test]
fn a_cleric_gets_up_to_heal() {
    let mut cleric = Cleric::seated();
    cleric
        .rig
        .receive(ClientEvent::World(WorldEvent::HitPoints {
            spawn_id: 9,
            current: 55,
            maximum: 100,
            items: ItemHitPoints::LeftOutOfCurrent,
        }));
    assert_eq!(cleric.beat(), Some(Posture::Standing));
}

#[test]
fn a_cleric_gets_up_for_an_affordable_buff() {
    let mut cleric = Cleric::seated();
    cleric.rig.host.motion.spells = cast_tests::buff_costing("5");
    assert_eq!(cleric.beat(), Some(Posture::Standing));
}

#[test]
fn a_cleric_gets_up_to_walk() {
    let mut cleric = Cleric::seated();
    let rig = &mut cleric.rig;
    rig.host.bind(
        rig.now,
        &mut rig.output,
        Some(Phase::WalkOut([1., -50., 4.])),
    );
    assert_eq!(cleric.beat(), Some(Posture::Standing));
}

#[test]
fn a_cleric_gets_up_under_attack() {
    let mut cleric = Cleric::seated();
    swing(&mut cleric.rig, 42, 9);
    assert_eq!(cleric.beat(), Some(Posture::Standing));
}

#[test]
fn a_cleric_gets_up_when_another_member_is_attacked() {
    let mut cleric = Cleric::seated();
    let mut member = attacker();
    member.spawn_id = 43;
    member.name = "Rin".into();
    member.kind = SpawnKind::Player;
    cleric.rig.receive(ClientEvent::World(WorldEvent::Group(
        eq_client_core::group::GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        },
    )));
    cleric
        .rig
        .receive(ClientEvent::World(WorldEvent::Spawns(vec![member])));
    swing(&mut cleric.rig, 42, 43);
    assert_eq!(cleric.beat(), Some(Posture::Standing));
}

// The server refuses an affordable buff for mana every time, also after the
// cleric has sat and gained some.
#[test]
fn a_refused_buff_gets_a_cleric_up_only_once_per_attempt() {
    let mut cleric = Cleric::seated();
    cleric.rig.host.until = Some(cleric.rig.now + Duration::from_secs(300));
    cleric.rig.host.motion.spells = cast_tests::buff_costing("5");
    let (mut mana, mut seated) = (cleric.maximum * 3 / 4, true);
    let (mut stood, mut sat, mut casts) = (0, 0, 0);
    // Two minutes in quarter seconds. Seated, mana rises every six.
    for step in 0..480 {
        let rig = &mut cleric.rig;
        if step % 24 == 23 && seated {
            mana += 5;
            rig.receive(ClientEvent::World(WorldEvent::Mana(mana)));
        }
        rig.now += Duration::from_millis(250);
        rig.host.motion.test_clock(rig.now);
        rig.host
            .prepare(Some(&mut cleric.floor), rig.now, &mut rig.output);
        let _ = rig.host.decide(rig.now, None, &mut rig.output);
        rig.tick(0);
        let sent: Vec<_> = rig.sent.try_iter().collect();
        for command in sent {
            if let ClientCommand::Casting(command) = &command
                && let eq_client_core::CastCommand::Spell { request_id, .. } = command.command
            {
                casts += 1;
                cast_tests::refuse_for_mana(rig, request_id, 2, 75);
            }
            match requested(command) {
                Some(Posture::Standing) => {
                    stood += 1;
                    seated = false;
                    rig.receive(ClientEvent::World(WorldEvent::Posture {
                        spawn_id: 9,
                        posture: PostureState::Standing,
                    }));
                }
                Some(Posture::Sitting) => {
                    sat += 1;
                    seated = true;
                    rig.receive(ClientEvent::World(WorldEvent::Posture {
                        spawn_id: 9,
                        posture: PostureState::Sitting,
                    }));
                }
                _ => {}
            }
        }
    }
    assert_eq!((casts, stood, sat), (2, 2, 2));
}
