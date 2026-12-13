//! Scheduled row producer controls through the existing target owner.
use super::*;
use crate::{
    clicks::testing::{click, press, release},
    online::testing,
};
use eq_client_core::{SpawnKind, WorldEvent, raid::RaidUpdate, targets::TargetCommand};
use std::sync::mpsc;

fn fixture(list: RaidList) -> (App, Entity, mpsc::Receiver<ClientCommand>) {
    let mut app = crate::testing::app();
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 1, testing::player(7));
    testing::news(
        &mut online,
        [
            WorldEvent::Raid(RaidUpdate::Created {
                leader: "Example".into(),
            }),
            WorldEvent::Raid(RaidUpdate::Listed(RaidMember {
                name: "Friend".into(),
                group: Some(0),
                class: 2,
                level: 10,
                group_leader: false,
            })),
        ],
    );
    let mut actor = testing::pet(8, 0);
    actor.name = "Friend".into();
    actor.kind = SpawnKind::Player;
    testing::spawn_entry(&mut online, 8, actor);
    let identity = (online.world().session_id(), online.world().raid_revision());
    let (sender, receiver) = mpsc::sync_channel(8);
    app.insert_resource(online)
        .insert_resource(Outbox::new(Some(sender)))
        .add_systems(Update, (crate::target::input, buttons).chain());
    let row = app
        .world_mut()
        .spawn((
            Button,
            Interaction::None,
            RaidRow {
                list,
                index: 0,
                name: "Friend".into(),
                identity,
            },
        ))
        .id();
    app.update();
    (app, row, receiver)
}

fn exactly_target(receiver: &mpsc::Receiver<ClientCommand>) {
    assert!(
        matches!(receiver.try_recv(), Ok(ClientCommand::Target(stamped))
        if matches!(stamped.command, TargetCommand::Select { spawn_id: Some(8), .. }))
    );
    assert!(receiver.try_recv().is_err());
}

#[test]
fn raid_row_left_press_requests_the_ordinary_target_in_members_and_notes() {
    // Failing-first witness: the old row callback changes RaidChoice only.
    for list in [RaidList::Grouped, RaidList::Ungrouped, RaidList::Notes] {
        let (mut app, row, receiver) = fixture(list);
        click(&mut app, row);
        exactly_target(&receiver);
        assert_eq!(
            app.world().resource::<RaidChoice>().0.as_deref(),
            Some("Friend")
        );
        assert_eq!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .target()
                .selected,
            Some(8)
        );
        click(&mut app, row);
        assert!(
            receiver.try_recv().is_err(),
            "ordinary current-target deduplication stays intact"
        );
    }
}

#[test]
fn raid_row_visual_selection_and_alternate_press_do_not_target() {
    for button in [None, Some(MouseButton::Right)] {
        let (mut app, row, receiver) = fixture(RaidList::Grouped);
        if let Some(button) = button {
            app.world_mut()
                .resource_mut::<ButtonInput<MouseButton>>()
                .press(button);
        }
        *app.world_mut().get_mut::<Interaction>(row).unwrap() = Interaction::Pressed;
        app.update();
        app.update();
        assert_eq!(
            app.world().resource::<RaidChoice>().0.as_deref(),
            Some("Friend")
        );
        assert!(receiver.try_recv().is_err());
        assert_eq!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .target()
                .selected,
            None
        );
    }
}

#[test]
fn raid_row_looters_blank_and_nonmember_do_not_request_a_target() {
    for (list, name) in [
        (RaidList::Looters, "Friend"),
        (RaidList::Grouped, ""),
        (RaidList::Notes, "Missing"),
    ] {
        let (mut app, row, receiver) = fixture(list);
        app.world_mut().get_mut::<RaidRow>(row).unwrap().name = name.into();
        click(&mut app, row);
        assert!(receiver.try_recv().is_err());
        assert_eq!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .target()
                .selected,
            None
        );
    }
}

#[test]
fn raid_row_pending_request_rejects_changed_roster_or_recycled_actor() {
    for replace_actor in [false, true] {
        let (mut app, row, receiver) = fixture(RaidList::Grouped);
        press(&mut app, Some(row));
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        if replace_actor {
            let actor = online.world().spawn(8).unwrap().state.clone();
            testing::spawn_entry(&mut online, 8, actor);
        } else {
            testing::news(
                &mut online,
                [WorldEvent::Raid(RaidUpdate::Removed {
                    member: "Friend".into(),
                })],
            );
        }
        drop(online);
        release(&mut app, Some(row));
        assert!(receiver.try_recv().is_err());
        assert_eq!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .target()
                .selected,
            None
        );
    }
}

#[test]
fn raid_row_old_admission_or_row_revision_cannot_target() {
    for admission in [false, true] {
        let (mut app, row, receiver) = fixture(RaidList::Grouped);
        if admission {
            press(&mut app, Some(row));
            testing::admit(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                2,
                testing::player(7),
            );
            release(&mut app, Some(row));
        } else {
            app.world_mut().get_mut::<RaidRow>(row).unwrap().identity.1 += 1;
            click(&mut app, row);
        }
        assert!(receiver.try_recv().is_err());
        assert_eq!(
            app.world()
                .resource::<OnlineState>()
                .world()
                .target()
                .selected,
            None
        );
    }
}

#[test]
fn raid_row_cast_or_safe_lock_discards_instead_of_replaying() {
    for locked in [false, true] {
        let (mut app, row, receiver) = fixture(RaidList::Grouped);
        press(&mut app, Some(row));
        if locked {
            app.insert_resource(crate::safe_lock::SafeLocked(true));
        } else {
            testing::pending_cast(&mut app.world_mut().resource_mut::<OnlineState>(), Some(10));
        }
        release(&mut app, Some(row));
        assert!(receiver.try_recv().is_err());
        app.insert_resource(crate::safe_lock::SafeLocked(false));
        testing::pending_cast(&mut app.world_mut().resource_mut::<OnlineState>(), None);
        app.update();
        assert!(receiver.try_recv().is_err());
        click(&mut app, row);
        exactly_target(&receiver);
    }
}

#[test]
fn raid_row_queue_refusal_keeps_target_and_does_not_replay() {
    let (mut app, row, old_receiver) = fixture(RaidList::Grouped);
    let (sender, receiver) = mpsc::sync_channel(0);
    app.insert_resource(Outbox::new(Some(sender)));
    click(&mut app, row);
    assert!(receiver.try_recv().is_err());
    assert!(old_receiver.try_recv().is_err());
    assert_eq!(
        app.world()
            .resource::<OnlineState>()
            .world()
            .target()
            .selected,
        None
    );
    app.update();
    assert!(receiver.try_recv().is_err());
}
