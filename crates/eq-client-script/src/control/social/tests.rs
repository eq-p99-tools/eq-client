use super::*;
use eq_client_core::{
    PlayerState, WorldEvent, WorldPosition, WorldUpdate,
    group::{GroupUpdate, InvitationId, InvitationKind},
    raid::{RaidMember, RaidUpdate},
    stamp::Admitted,
    targets::{TargetAnswer, TargetState},
    world::{Link, NoSpells},
};
use serde_json::json;
use std::time::Instant;

fn player(spawn_id: u16) -> PlayerState {
    PlayerState {
        name: "Example".into(),
        titanium_environment: None,
        titanium_profile_type: None,
        titanium_profile_expansions: None,
        titanium_aa_game_master: None,
        base_attributes: None,
        deity: None,
        class: Some(1),
        spawn_id,
        race: 1,
        gender: 0,
        level: 1,
        position: WorldPosition::default(),
        mana: 0,
        endurance: Some(0),
        skills: None,
        practice_points: None,
        languages: None,
        intoxication: None,
        disciplines: None,
        spell_refresh_ms: None,
        memorized_spells: [None; 8],
        size: 0.0,
        walk_speed: 0.0,
        run_speed: 0.0,
        hp_percent: Some(100),
        appearance: eq_client_core::appearance::Appearance::default(),
        listing: eq_client_core::listing::Listing::default(),
        name_parts: eq_client_core::names::NameParts::default(),
        posture: None,
    }
}

fn apply(world: &mut ClientWorld, event: WorldEvent) {
    let _ = world.apply(&WorldUpdate::Game(event), Instant::now(), &NoSpells);
}

fn admitted(capabilities: Vec<Capability>) -> ClientWorld {
    let mut world = ClientWorld::default();
    let mut own = player(9);
    own.listing.guild = Some(11);
    apply(
        &mut world,
        WorldEvent::Entered {
            capabilities,
            choices: vec![],
            session_id: 7,
            zone: "samplezone".into(),
            player: Box::new(own),
            far_clip: None,
            zone_id: 0,
            server: eq_client_core::server_rules::Server::EqEmu,
        },
    );
    let _ = world.apply(
        &WorldUpdate::Connection(Link::Connected),
        Instant::now(),
        &NoSpells,
    );
    world
}

fn roster(leader: &str) -> WorldEvent {
    WorldEvent::Group(GroupUpdate::Members {
        leader: leader.into(),
        members: vec!["Rin".into(), "Kai".into()],
    })
}

fn select(spawn_id: Option<u16>, revision: u64) -> WorldEvent {
    WorldEvent::TargetAnswer(Admitted {
        session_id: 7,
        event: TargetAnswer::Changed {
            request_id: 0,
            state: TargetState {
                revision,
                spawn_id,
                available: true,
            },
        },
    })
}

#[test]
fn exact_action_fields_cannot_inject_a_second_command() {
    for invalid in [
        json!({"kind":"group_leave","name":"Rin"}),
        json!({"kind":"group_disband","target":"Kai"}),
        json!({"kind":"group_decline","invitation_id":0}),
        json!({"kind":"group_leader","name":"Rin"}),
        json!({"kind":"assist","spawn_id":0,"revision":7}),
        json!({"kind":"assist","spawn_id":65536,"revision":7}),
        json!({"kind":"assist","spawn_id":5,"revision":0}),
        json!({"kind":"tell","recipient":"A B","text":"hello"}),
        json!({"kind":"tell","recipient":"A".repeat(64),"text":"hello"}),
        json!({"kind":"tell","recipient":"/camp","text":"hello"}),
        json!({"kind":"tell","recipient":"Rin","text":"/camp"}),
        json!({"kind":"group_chat","text":"line\n/camp"}),
        json!({"kind":"guild_chat","text":"#command"}),
        json!({"kind":"raid_chat","text":"a".repeat(121)}),
        json!({"kind":"raid_chat","text":"ok","source":"camp"}),
    ] {
        assert!(Social::parse(&invalid).is_err(), "{invalid}");
    }
}

#[test]
fn decline_is_tied_to_one_offer_even_if_the_same_inviter_reappears() {
    let mut world = admitted(vec![Capability::Grouping]);
    let offer = |id| {
        WorldEvent::Group(GroupUpdate::Invited {
            inviter: "Rin".into(),
            player: "Example".into(),
            id: InvitationId::new(id),
            kind: InvitationKind::Existing,
        })
    };
    let absent = Observed::capture(&world);
    apply(&mut world, offer(4));
    let seen = Observed::capture(&world);
    let action = Social::parse(&json!({"kind":"group_decline","invitation_id":4})).unwrap();
    assert_eq!(action.slash(), "/disband");
    assert_eq!(action.check(&world, &absent), Err("invitation_changed"));
    action.check(&world, &seen).unwrap();
    let ClientCommand::Group(sent) = action.command(&world, Stamp::now(7)).unwrap() else {
        panic!("expected group command");
    };
    assert_eq!(
        sent.command,
        GroupCommand::Decline {
            inviter: "Rin".into(),
            invitation_id: InvitationId::new(4),
        }
    );
    apply(
        &mut world,
        WorldEvent::Group(GroupUpdate::Declining {
            inviter: "Rin".into(),
        }),
    );
    apply(&mut world, offer(5));
    assert_eq!(action.check(&world, &seen), Err("invitation_changed"));
    assert_eq!(
        Social::GroupDecline(5).check(&world, &seen),
        Err("invitation_changed")
    );
    assert!(action.command(&world, Stamp::now(7)).is_err());
}

#[test]
fn disband_is_never_a_member_removal_or_a_leader_change() {
    let mut world = admitted(vec![Capability::Grouping, Capability::Targeting]);
    apply(&mut world, roster(""));
    assert!(!offered(&world, "group_leave"));
    apply(&mut world, roster("Rin"));
    let seen = Observed::capture(&world);
    Social::GroupLeave.check(&world, &seen).unwrap();
    assert!(!offered(&world, "group_disband"));
    apply(&mut world, roster("Example"));
    assert_eq!(
        Social::GroupLeave.check(&world, &seen),
        Err("group_changed")
    );
    assert!(!offered(&world, "group_disband"));
    apply(&mut world, select(None, 1));
    let clear = Observed::capture(&world);
    Social::GroupDisband.check(&world, &clear).unwrap();
    let ClientCommand::Group(sent) = Social::GroupDisband.command(&world, Stamp::now(7)).unwrap()
    else {
        panic!("expected group command");
    };
    assert_eq!(sent.command, GroupCommand::Disband);
    apply(&mut world, select(Some(9), 2));
    assert!(!offered(&world, "group_disband"));
    apply(&mut world, select(None, 3));
    assert_eq!(
        Social::GroupDisband.check(&world, &clear),
        Err("target_changed")
    );
    let current = Observed::capture(&world);
    apply(
        &mut world,
        WorldEvent::Group(GroupUpdate::Joined {
            member: "Mar".into(),
        }),
    );
    assert_eq!(
        Social::GroupDisband.check(&world, &current),
        Err("group_changed")
    );
}

#[test]
fn typed_speech_is_stamped_and_group_chat_cannot_follow_a_roster_change() {
    let mut world = admitted(vec![Capability::Talking]);
    assert!(!offered(&world, "group_chat"));
    apply(&mut world, roster("Rin"));
    let seen = Observed::capture(&world);
    for (action, slash, expected) in [
        (
            json!({"kind":"tell","recipient":"Rin","text":"hi"}),
            "/tell Rin hi",
            OutboundChat::Tell {
                recipient: "Rin".into(),
                message: "hi".into(),
            },
        ),
        (
            json!({"kind":"group_chat","text":"hi"}),
            "/gsay hi",
            OutboundChat::Group("hi".into()),
        ),
        (
            json!({"kind":"guild_chat","text":"hi"}),
            "/guildsay hi",
            OutboundChat::Guild("hi".into()),
        ),
    ] {
        let social = Social::parse(&action).unwrap();
        social.check(&world, &seen).unwrap();
        assert_eq!(social.slash(), slash);
        assert_eq!(social.chat().as_ref(), Some(&expected));
        let stamp = Stamp::now(7);
        let ClientCommand::Chat(sent) = social.command(&world, stamp).unwrap() else {
            panic!("expected chat command");
        };
        assert_eq!(sent.stamp, stamp);
        assert!(matches!(sent.command,
            ChatCommand::InAdmission { message, tongue } if message == expected && tongue == Tongue::COMMON));
        assert!(social.command(&world, Stamp::now(8)).is_err());
    }
    apply(&mut world, roster("Kai"));
    let group = Social::parse(&json!({"kind":"group_chat","text":"hi"})).unwrap();
    assert_eq!(group.check(&world, &seen), Err("group_changed"));
    assert!(!offered(&admitted(vec![]), "tell"));
}

#[test]
fn raid_chat_requires_received_membership_and_the_same_raid() {
    let mut world = admitted(vec![Capability::Talking]);
    let create = || {
        WorldEvent::Raid(RaidUpdate::Created {
            leader: "Rin".into(),
        })
    };
    let list = || {
        WorldEvent::Raid(RaidUpdate::Listed(RaidMember {
            name: "Example".into(),
            group: Some(0),
            level: 1,
            class: 1,
            group_leader: false,
        }))
    };
    apply(&mut world, create());
    assert!(!offered(&world, "raid_chat"));
    apply(&mut world, list());
    let seen = Observed::capture(&world);
    let action = Social::parse(&json!({"kind":"raid_chat","text":"hi"})).unwrap();
    action.check(&world, &seen).unwrap();
    assert_eq!(action.slash(), "/rsay hi");
    assert_eq!(action.chat(), Some(OutboundChat::Raid("hi".into())));
    apply(&mut world, create());
    apply(&mut world, list());
    assert_eq!(action.check(&world, &seen), Err("raid_changed"));
}
