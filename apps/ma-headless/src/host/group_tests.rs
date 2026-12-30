//! Synthetic launches and SDK events through the real host setup queue.
#[path = "group_tests/diagnostics.rs"]
mod diagnostics;
#[path = "group_tests/people.rs"]
mod people;

use super::*;
use eq_client_core::{
    PostureState, SpawnKind, SpawnState,
    group::{GroupCommand, GroupUpdate, InvitationId, InvitationKind},
};

pub(super) fn roster_field(key: &str) -> Option<String> {
    field(key).or_else(|| {
        let (name, index) = key.rsplit_once('_')?;
        let character = match index {
            "3" => "Tavi",
            "4" => "Mira",
            "5" => "Vela",
            "6" => "Rook",
            "7" => "Zara",
            _ => return None,
        };
        match name {
            "EQ_ACCOUNT" => Some(format!("example{index}")),
            "EQ_CHARACTER" => Some(character.into()),
            "EQ_PASSWORD" => Some("unused".into()),
            _ => None,
        }
    })
}

fn launch_args(count: &str, flags: &[&str]) -> Args {
    args(
        &[
            &[
                "--policy",
                "heuristic",
                "--eq-dir",
                "fixture",
                "--sessions",
                count,
            ][..],
            flags,
        ]
        .concat(),
    )
}

#[test]
fn grouping_requires_policy_geometry_and_one_leader_mode() {
    for flags in [&["--group"][..], &["--group-leader", "Captain"][..]] {
        for incomplete in [
            &["test", "--policy", "heuristic"][..],
            &["test", "--eq-dir", "fixture"][..],
        ] {
            assert!(Args::try_parse_from([incomplete, flags].concat()).is_err());
        }
    }
    assert!(
        Args::try_parse_from([
            "test",
            "--policy",
            "heuristic",
            "--eq-dir",
            "fixture",
            "--sessions",
            "2",
            "--group",
            "--group-leader",
            "Captain"
        ])
        .is_err()
    );
}

#[test]
fn launch_counts_the_external_leader_and_validates_all_names() {
    for (count, valid) in [("1", false), ("2", true), ("6", true), ("7", false)] {
        assert_eq!(
            launch_args(count, &["--group"])
                .clients(roster_field)
                .is_ok(),
            valid
        );
    }
    for (count, valid) in [("1", true), ("5", true), ("6", false)] {
        assert_eq!(
            launch_args(count, &["--group-leader", "Captain"])
                .clients(roster_field)
                .is_ok(),
            valid
        );
    }
    for invalid in [
        " ",
        "fRiEND",
        "TeSter",
        "Two Words",
        "A,B",
        "Name\n",
        &"a".repeat(64),
    ] {
        assert!(
            launch_args("2", &["--group-leader", invalid])
                .clients(field)
                .is_err()
        );
        assert!(
            launch_args("3", &["--group"])
                .clients(|key| match key {
                    "EQ_CHARACTER_3" => Some(invalid.into()),
                    _ => roster_field(key),
                })
                .is_err()
        );
    }
}

fn slot(count: &str, flags: &[&str], slot: u32) -> Rig {
    let launch = launch_args(count, flags)
        .clients(roster_field)
        .unwrap()
        .into_iter()
        .find(|launch| launch.slot == slot)
        .unwrap();
    let mut rig = Rig::for_slot(launch.slot, launch.options, 16);
    rig.host.group = launch.group;
    rig.tick(0);
    assert!(rig.sent.try_recv().is_err());
    let mut entry = entered(7);
    let ClientEvent::World(WorldEvent::Entered {
        capabilities,
        player,
        ..
    }) = &mut entry
    else {
        unreachable!()
    };
    capabilities.push(Capability::Grouping);
    player.name = roster_field(&format!("EQ_CHARACTER_{slot}")).unwrap();
    rig.receive(entry);
    rig
}

fn peer(spawn_id: u16, name: &str, kind: SpawnKind) -> SpawnState {
    let p = player(spawn_id);
    SpawnState {
        body_type: None,
        class: Some(1),
        spawn_id,
        name: name.into(),
        kind,
        race: p.race,
        gender: p.gender,
        position: p.position,
        velocity: [0.; 3],
        forward: 0.,
        walk_speed: p.walk_speed,
        run_speed: p.run_speed,
        size: 6.,
        invisible: false,
        appearance: p.appearance,
        level: p.level,
        listing: p.listing,
        name_parts: p.name_parts,
        pet_owner: None,
        hp_percent: p.hp_percent,
        posture: Some(PostureState::Standing),
    }
}

fn offer(rig: &mut Rig, inviter: &str, id: u64) {
    let player = rig.host.world.player().unwrap().name.clone();
    rig.receive(ClientEvent::World(WorldEvent::Group(
        GroupUpdate::Invited {
            inviter: inviter.into(),
            player,
            kind: InvitationKind::Initial,
            id: InvitationId::new(id),
        },
    )));
    assert_eq!(rig.host.world.group_invitation_id(), InvitationId::new(id));
}

fn poll(rig: &mut Rig, expected: Option<GroupCommand>) {
    rig.now += Duration::from_secs(1);
    rig.tick(0);
    assert!(!rig.host.done());
    if let Some(expected) = expected {
        let ClientCommand::Group(command) = rig.sent.try_recv().expect("missing group command")
        else {
            panic!("unexpected non-group command")
        };
        assert_eq!(command.stamp.session_id, 7);
        assert_eq!(command.command, expected);
    }
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn slot_one_spaces_offers_independently_even_when_a_peer_respawns() {
    let mut rig = slot("3", &["--group"], 1);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![
        peer(10, "Stranger", SpawnKind::Player),
        peer(11, "Friend", SpawnKind::Npc),
    ])));
    poll(&mut rig, None);
    rig.receive(ClientEvent::World(WorldEvent::Despawn(11)));
    // Slot three arrives first. Its unanswered offer must not block slot two.
    for (id, name) in [(12, "Tavi"), (13, "Friend")] {
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
            id,
            name,
            SpawnKind::Player,
        )])));
        poll(&mut rig, Some(GroupCommand::Invite { name: name.into() }));
        rig.receive(ClientEvent::World(WorldEvent::Group(
            GroupUpdate::Inviting {
                player: name.into(),
            },
        )));
    }
    rig.receive(ClientEvent::World(WorldEvent::Despawn(13)));
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
        14,
        "Friend",
        SpawnKind::Player,
    )])));
    for _ in 0..12 {
        poll(&mut rig, None);
    }
    assert!(!rig.host.group_ready());
}

#[test]
fn a_lost_offer_repeats_until_the_leader_sees_the_join_or_runs_out() {
    for joins in [true, false] {
        let mut rig = slot("2", &["--group"], 1);
        rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
        rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
            11,
            "Friend",
            SpawnKind::Player,
        )])));
        for second in 0..=91 {
            if second == 32 && joins {
                members(&mut rig, "Tester", &["Friend"]);
            }
            let invite = matches!(second, 0 | 30) || second == 60 && !joins;
            poll(
                &mut rig,
                invite.then(|| GroupCommand::Invite {
                    name: "Friend".into(),
                }),
            );
            if invite {
                rig.receive(ClientEvent::World(WorldEvent::Group(
                    GroupUpdate::Inviting {
                        player: "Friend".into(),
                    },
                )));
            }
            assert_eq!(rig.host.group_ready(), joins && second >= 32);
        }
    }
}

#[test]
fn a_lost_acceptance_needs_a_new_offer_from_the_leader() {
    let mut rig = slot("2", &["--group"], 2);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
        11,
        "Tester",
        SpawnKind::Player,
    )])));
    for id in [41, 42] {
        offer(&mut rig, "Tester", id);
        poll(
            &mut rig,
            Some(GroupCommand::Follow {
                inviter: "Tester".into(),
                invitation_id: InvitationId::new(id),
            }),
        );
        poll(&mut rig, None);
        rig.receive(ClientEvent::World(WorldEvent::Group(
            GroupUpdate::Following {
                inviter: "Tester".into(),
            },
        )));
        rig.now += Duration::from_secs(27);
        poll(&mut rig, None);
        assert!(!rig.host.group_ready());
    }
    members(&mut rig, "Tester", &["Tester"]);
    assert!(rig.host.group_ready());
}

#[test]
fn member_preserves_current_invitation_until_zone_ready() {
    let mut rig = slot("2", &["--group"], 2);
    offer(&mut rig, "Tester", 41);
    poll(&mut rig, None);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    poll(
        &mut rig,
        Some(GroupCommand::Follow {
            inviter: "Tester".into(),
            invitation_id: InvitationId::new(41),
        }),
    );
    poll(&mut rig, None);
}

#[test]
fn external_leader_replaces_slot_one_even_when_peers_are_present() {
    let mut rig = slot("2", &["--group-leader", "Captain"], 1);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
        10,
        "Friend",
        SpawnKind::Player,
    )])));
    poll(&mut rig, None);
    offer(&mut rig, "Captain", 983);
    poll(
        &mut rig,
        Some(GroupCommand::Follow {
            inviter: "Captain".into(),
            invitation_id: InvitationId::new(983),
        }),
    );
    poll(&mut rig, None);
}

fn decline(rig: &mut Rig, inviter: &str, id: u64) {
    offer(rig, inviter, id);
    poll(
        rig,
        Some(GroupCommand::Decline {
            inviter: inviter.into(),
            invitation_id: InvitationId::new(id),
        }),
    );
    // A queue entry and even a timeout leave the offer pending. Neither
    // justifies clearing it ourselves or submitting another answer.
    poll(rig, None);
    rig.now += RECEIPT_LIMIT;
    poll(rig, None);
    assert_eq!(rig.host.world.group_invitation_id(), InvitationId::new(id));
    rig.receive(ClientEvent::World(WorldEvent::Group(
        GroupUpdate::Declining {
            inviter: inviter.into(),
        },
    )));
    assert!(rig.host.world.group_invitation_id().is_none());
}

#[test]
fn setup_declines_a_stranger_then_accepts_only_the_requested_leader() {
    for (flags, inviter, leader) in [
        (&["--group"][..], "Stranger", "Tester"),
        (&["--group-leader", "Captain"][..], "Tester", "Captain"),
    ] {
        let mut rig = slot("2", flags, 2);
        rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
        decline(&mut rig, inviter, 29);
        decline(&mut rig, inviter, 30);
        offer(&mut rig, leader, 31);
        poll(
            &mut rig,
            Some(GroupCommand::Follow {
                inviter: leader.into(),
                invitation_id: InvitationId::new(31),
            }),
        );
        poll(&mut rig, None);
    }
}

#[test]
fn setup_declines_an_offer_to_slot_one_before_inviting_a_visible_peer() {
    let mut rig = slot("2", &["--group"], 1);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
        11,
        "Friend",
        SpawnKind::Player,
    )])));
    decline(&mut rig, "Stranger", 29);
    poll(
        &mut rig,
        Some(GroupCommand::Invite {
            name: "Friend".into(),
        }),
    );
    poll(&mut rig, None);
}

#[test]
fn outside_setup_other_invitations_are_left_unanswered() {
    for flags in [&[][..], &["--group"][..]] {
        let mut rig = slot("2", flags, 2);
        rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
        if rig.host.group.is_some() {
            rig.host.start_group_run(rig.now, &mut rig.output);
        }
        offer(&mut rig, "Stranger", 29);
        poll(&mut rig, None);
        assert_eq!(rig.host.world.group_invitation_id(), InvitationId::new(29));
    }
}

fn members(rig: &mut Rig, leader: &str, peers: &[&str]) {
    rig.receive(ClientEvent::World(WorldEvent::Group(
        GroupUpdate::Members {
            leader: leader.into(),
            members: peers.iter().map(|name| (*name).into()).collect(),
        },
    )));
}

#[test]
fn run_clock_waits_for_the_right_leader_roster_and_zone_peers() {
    let mut rig = slot("3", &["--group"], 2);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![
        peer(10, "Tester", SpawnKind::Player),
        peer(11, "Stranger", SpawnKind::Player),
    ])));
    // Setup can take longer than this rig's entire 20-second run.
    rig.now += Duration::from_secs(24);
    poll(&mut rig, None);
    offer(&mut rig, "Tester", 53);
    poll(
        &mut rig,
        Some(GroupCommand::Follow {
            inviter: "Tester".into(),
            invitation_id: InvitationId::new(53),
        }),
    );
    rig.receive(ClientEvent::World(WorldEvent::Group(
        GroupUpdate::Following {
            inviter: "Tester".into(),
        },
    )));
    assert!(!rig.host.group_ready());
    members(&mut rig, "Tester", &["Tester", "Tavi"]);
    assert!(!rig.host.group_ready());
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
        12,
        "Tavi",
        SpawnKind::Player,
    )])));
    members(&mut rig, "Tavi", &["Tester", "Tavi"]);
    assert!(!rig.host.group_ready());
    members(&mut rig, "Tester", &["Tester", "Stranger"]);
    assert!(!rig.host.group_ready());
    members(&mut rig, "Tester", &["Tavi", "Tester"]);
    assert!(rig.host.group_ready());
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
        13,
        "tAVI",
        SpawnKind::Player,
    )])));
    assert!(!rig.host.group_ready());
    rig.receive(ClientEvent::World(WorldEvent::Despawn(13)));
    assert!(rig.host.group_ready());
    rig.host.start_group_run(rig.now, &mut rig.output);

    let command = ClientCommand::Group(
        rig.host
            .queue
            .peek(&rig.host.world)
            .unwrap()
            .on(rig.host.world.group_invite("Stranger")),
    );
    assert!(matches!(
        rig.host.queue.deliver(&rig.host.world, command),
        Err(Refusal::Unavailable(Capability::Grouping))
    ));
    rig.tick(19);
    assert!(rig.sent.try_recv().is_err());
    rig.tick(20);
    check_camp(&rig.sent);
}
