use super::*;

fn setup(players: &[&str], essential: &[&str]) -> Args {
    let mut args = launch_args(
        "3",
        &[
            "--group",
            "--camp-plan",
            concat!(env!("CARGO_MANIFEST_DIR"), "/examples/camp.json"),
            "--record-trajectories",
            "fixture.eqtraj",
            "--record-debug-text",
        ],
    );
    let plan = args.camp_plan.as_mut().unwrap();
    plan.players = players.iter().map(|s| (*s).into()).collect();
    plan.essential_players = essential.iter().map(|s| (*s).into()).collect();
    args
}

#[test]
fn check_the_combined_roster_and_disable_recording_names_before_login() {
    for (people, required) in [
        (&["tester"][..], &[][..]),
        (&["Two Words"], &[]),
        (&["One", "oNE"], &[]),
        (&["One"], &["Two"]),
        (&["One"], &["One", "one"]),
        (&["One", "Two", "Three", "Four"], &[]),
    ] {
        assert!(setup(people, required).clients(roster_field).is_err());
    }
    let launches = setup(&["One", "Two", "Three"], &["oNe"])
        .clients(roster_field)
        .unwrap();
    assert_eq!(launches.len(), 3);
    assert!(launches.iter().all(|l| !l.options.record_debug_text));
}

fn planned_slot(index: u32, essential: bool) -> Rig {
    let mut rig = slot("3", &["--group"], index);
    let mut launches = setup(&["Guest"], if essential { &["guest"] } else { &[] })
        .clients(roster_field)
        .unwrap();
    rig.host.group = launches.remove(index as usize - 1).group;
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    assert_eq!(rig.host.until, Some(rig.now + Duration::from_secs(300)));
    let other = if index == 1 { "Friend" } else { "Tester" };
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![
        peer(11, other, SpawnKind::Player),
        peer(12, "Tavi", SpawnKind::Player),
        peer(13, "Stranger", SpawnKind::Player),
    ])));
    members(&mut rig, "Tester", &[other, "Tavi"]);
    rig
}

fn show(rig: &mut Rig) {
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
        14,
        "Guest",
        SpawnKind::Player,
    )])));
}

fn invite(rig: &mut Rig) {
    let Some(ClientCommand::Group(sent)) = rig
        .sent
        .try_iter()
        .find(|c| matches!(c, ClientCommand::Group(_)))
    else {
        panic!("no invitation for person 1")
    };
    assert!(matches!(sent.command,GroupCommand::Invite {name} if name == "Guest"));
    no_invite(rig);
}

fn no_invite(rig: &mut Rig) {
    assert!(
        !rig.sent
            .try_iter()
            .any(|c| matches!(c, ClientCommand::Group(_)))
    );
}

#[test]
fn only_the_leader_makes_three_spaced_offers_then_allows_an_optional_absence() {
    for visible in [true, false] {
        let mut rig = planned_slot(1, false);
        if visible {
            show(&mut rig);
        }
        for at in [0, 30, 60] {
            rig.tick(at);
            if visible {
                invite(&mut rig);
            } else {
                no_invite(&mut rig);
            }
            rig.tick(at + 29);
            no_invite(&mut rig);
            assert!(!rig.host.group_ready());
        }
        rig.tick(90);
        no_invite(&mut rig);
        assert!(rig.host.group_ready());
    }
    let mut follower = planned_slot(2, false);
    show(&mut follower);
    follower.tick(1);
    no_invite(&mut follower);
    assert!(follower.host.group_ready());
}

#[test]
fn a_full_group_skips_only_optional_people_without_spending_offers() {
    for essential in [false, true] {
        let mut rig = planned_slot(1, essential);
        show(&mut rig);
        members(
            &mut rig,
            "Tester",
            &["Friend", "Tavi", "Stranger", "Four", "Five"],
        );
        rig.tick(1);
        no_invite(&mut rig);
        assert_eq!(rig.host.group_ready(), !essential);
        members(&mut rig, "Tester", &["Friend", "Tavi", "Stranger", "Four"]);
        assert!(!rig.host.group_ready());
        rig.tick(2);
        invite(&mut rig);
    }
}

#[test]
fn each_slot_needs_essential_members_in_the_window_and_in_view() {
    for index in [1, 2] {
        let mut rig = planned_slot(index, true);
        let other = if index == 1 { "Friend" } else { "Tester" };
        show(&mut rig);
        assert!(!rig.host.group_ready());
        members(&mut rig, "Tester", &[other, "Tavi", "Guest", "Stranger"]);
        assert!(rig.host.group_ready());
        rig.receive(ClientEvent::World(WorldEvent::Despawn(14)));
        assert!(!rig.host.group_ready());
        rig.tick(299);
        assert!(rig.host.camp_deadline.is_none());
        rig.tick(300);
        assert!(rig.host.camp_deadline.is_some());
        let (group, world, _) = rig.host.setup_snapshot().unwrap();
        assert_eq!(group.people.missing(world), Some(1));
    }
}

#[test]
fn a_required_person_arriving_late_still_gets_an_invitation() {
    let mut rig = planned_slot(1, true);
    for at in [0, 30, 60, 90, 180] {
        rig.tick(at);
        no_invite(&mut rig);
        assert!(!rig.host.group_ready());
    }
    show(&mut rig);
    rig.tick(181);
    invite(&mut rig);
    members(&mut rig, "Tester", &["Friend", "Tavi", "Guest"]);
    assert!(rig.host.group_ready());
}

fn line(rig: &mut Rig, from: &str, text: &str, tell: bool) {
    use eq_client_core::chat::{ChannelName, ChatLine, Message, Source};
    rig.host.apply(
        &WorldUpdate::Chat(ChatLine {
            channel: if tell {
                ChannelName::Tell
            } else {
                ChannelName::Group
            },
            sender: Some(from.into()),
            target: None,
            message: Message {
                message: None,
                message_hex: None,
                text: text.into(),
                item_links: vec![],
            },
            source: Source::Server,
            message_type: None,
            tongue: None,
        }),
        rig.now,
        &mut rig.output,
    );
}

#[test]
fn a_visible_departure_needs_a_whole_tell_but_returning_to_view_gets_one_offer() {
    let mut rig = planned_slot(1, true);
    show(&mut rig);
    members(&mut rig, "Tester", &["Friend", "Tavi", "Guest"]);
    assert!(rig.host.group_ready());
    rig.host.start_group_run(rig.now, &mut rig.output);
    members(&mut rig, "Tester", &["Friend", "Tavi"]);
    for (from, text, tell) in [
        ("Guest", "inv please", true),
        ("Guest", "inv", false),
        ("Stranger", "invite", true),
    ] {
        line(&mut rig, from, text, tell);
        rig.tick(1);
        no_invite(&mut rig);
    }
    for text in ["INV", "invite"] {
        line(&mut rig, "Guest", text, true);
        rig.tick(2);
        invite(&mut rig);
        rig.tick(3);
        no_invite(&mut rig);
    }
    rig.receive(ClientEvent::World(WorldEvent::Despawn(14)));
    show(&mut rig);
    rig.tick(4);
    invite(&mut rig);
    rig.tick(5);
    no_invite(&mut rig);
    assert!(rig.host.in_run(rig.now));
}

#[test]
fn a_return_before_the_group_window_waits_for_confirmed_leadership() {
    for still_joined in [false, true] {
        let mut rig = planned_slot(1, false);
        show(&mut rig);
        members(&mut rig, "Tester", &["Friend", "Tavi", "Guest"]);
        rig.host.start_group_run(rig.now, &mut rig.output);
        rig.receive(ClientEvent::World(WorldEvent::Despawn(14)));
        rig.receive(ClientEvent::Progress(ConnectionStage::ConnectingZone));
        let mut entry = entered(8);
        if let ClientEvent::World(WorldEvent::Entered {
            capabilities,
            player,
            ..
        }) = &mut entry
        {
            capabilities.push(Capability::Grouping);
            player.name = "Tester".into();
        }
        rig.receive(entry);
        rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
        show(&mut rig);
        assert!(rig.host.world.group().is_none());
        rig.tick(1);
        no_invite(&mut rig);
        members(&mut rig, "Friend", &["Friend", "Tavi"]);
        rig.tick(2);
        no_invite(&mut rig);
        if still_joined {
            members(&mut rig, "Tester", &["Friend", "Tavi", "Guest"]);
            rig.tick(3);
            no_invite(&mut rig);
        } else {
            members(&mut rig, "Tester", &["Friend", "Tavi"]);
            rig.tick(3);
            invite(&mut rig);
        }
        rig.tick(4);
        no_invite(&mut rig);
    }
}

#[test]
fn setup_accepts_a_private_request_even_after_three_unanswered_offers() {
    let mut rig = planned_slot(1, true);
    show(&mut rig);
    for at in [0, 30, 60] {
        rig.tick(at);
        invite(&mut rig);
    }
    rig.now += Duration::from_secs(95);
    for (from, text, tell) in [
        ("Guest", "inv please", true),
        ("Guest", "inv", false),
        ("Stranger", "invite", true),
    ] {
        line(&mut rig, from, text, tell);
        rig.tick(0);
        no_invite(&mut rig);
    }
    for text in ["inv", "Invite"] {
        line(&mut rig, "Guest", text, true);
        rig.tick(0);
        invite(&mut rig);
        rig.tick(1);
        no_invite(&mut rig);
    }
    assert!(!rig.host.group_ready());
    members(&mut rig, "Tester", &["Friend", "Tavi", "Guest"]);
    assert!(rig.host.group_ready());
}
