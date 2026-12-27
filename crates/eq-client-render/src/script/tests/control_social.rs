//! Direct controls through the ordinary graphical slash and chat owners.
use super::*;
use eq_client_core::{
    ClientCommand, OutboundChat,
    group::{GroupCommand, GroupUpdate, InvitationId, InvitationKind},
    socials::SocialCommand,
    stamp::Admitted,
    targets::{TargetAnswer, TargetState},
};
use std::sync::mpsc::{Receiver, sync_channel};

fn fixture() -> (App, Receiver<ClientCommand>) {
    let mut app = admitted();
    let (tx, rx) = sync_channel(4);
    app.insert_resource(crate::outbox::Outbox::new(Some(tx)));
    (app, rx)
}

fn roster(leader: &str) -> WorldEvent {
    WorldEvent::Group(GroupUpdate::Members {
        leader: leader.into(),
        members: vec!["Rin".into(), "Kai".into()],
    })
}

fn target(id: Option<u16>) -> WorldEvent {
    WorldEvent::TargetAnswer(Admitted {
        session_id: 7,
        event: TargetAnswer::Changed {
            request_id: 0,
            state: TargetState {
                revision: if id.is_some() { 901 } else { 902 },
                spawn_id: id,
                available: true,
            },
        },
    })
}

#[test]
fn direct_tell_and_group_chat_queue_literal_admission_bound_words() {
    for (action, expected) in [
        (
            json!({"kind":"tell","recipient":"Rin","text":"hi"}),
            OutboundChat::Tell {
                recipient: "Rin".into(),
                message: "hi".into(),
            },
        ),
        (
            json!({"kind":"group_chat","text":"hi"}),
            OutboundChat::Group("hi".into()),
        ),
    ] {
        let (mut app, rx) = fixture();
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [roster("Rin")],
        );
        observe_agent(&mut app);
        assert_eq!(request(&mut app, 1, direct(action)).code, "start_queued");
        frame(&mut app, 10);
        let ClientCommand::Chat(sent) = rx.try_recv().unwrap() else {
            panic!("expected chat");
        };
        assert_eq!(sent.stamp.session_id, 7);
        assert_eq!(
            sent.command,
            ChatCommand::InAdmission {
                message: expected,
                tongue: eq_client_core::Tongue::COMMON,
            }
        );
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn the_disband_line_keeps_its_observed_meaning() {
    for (leader, action) in [("Rin", "group_leave"), ("Example", "group_disband")] {
        for stale in [false, true] {
            let (mut app, rx) = fixture();
            session::news(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [roster(leader), target(None)],
            );
            observe_agent(&mut app);
            if stale {
                session::news(
                    &mut app.world_mut().resource_mut::<OnlineState>(),
                    [roster("Kai")],
                );
            }
            let receipt = request(&mut app, 1, direct(json!({"kind":action})));
            if stale {
                assert_eq!(receipt.code, "group_changed");
            } else {
                assert_eq!(receipt.code, "start_queued");
                let ClientCommand::Group(sent) = rx.try_recv().unwrap() else {
                    panic!("expected group");
                };
                assert_eq!(sent.stamp.session_id, 7);
                assert_eq!(sent.command, GroupCommand::Disband);
            }
            assert!(rx.try_recv().is_err());
        }
    }
}

#[test]
fn direct_decline_cannot_become_disband_after_an_offer_is_withdrawn() {
    for withdrawn in [false, true] {
        let (mut app, rx) = fixture();
        session::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::Group(GroupUpdate::Invited {
                inviter: "Rin".into(),
                player: "Example".into(),
                kind: InvitationKind::Existing,
                id: InvitationId::new(4),
            })],
        );
        observe_agent(&mut app);
        if withdrawn {
            session::news(
                &mut app.world_mut().resource_mut::<OnlineState>(),
                [roster("Example"), target(None)],
            );
        }
        let receipt = request(
            &mut app,
            1,
            direct(json!({"kind":"group_decline","invitation_id":4})),
        );
        if withdrawn {
            assert_eq!(receipt.code, "invitation_changed");
        } else {
            assert_eq!(receipt.code, "start_queued");
            let ClientCommand::Group(sent) = rx.try_recv().unwrap() else {
                panic!("expected decline");
            };
            assert_eq!(
                sent.command,
                GroupCommand::Decline {
                    inviter: "Rin".into(),
                    invitation_id: InvitationId::new(4),
                }
            );
        }
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn assist_never_changes_the_players_attack_preference() {
    use crate::options::OptionsState;
    for (on, change, clear) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (false, false, false),
    ] {
        let (mut app, rx) = fixture();
        app.world_mut()
            .resource_mut::<crate::ViewerSettings>()
            .0
            .installed_client = eq_client_assets::ui::InstalledClient::Titanium;
        app.init_resource::<OptionsState>();
        app.world_mut()
            .resource_mut::<OptionsState>()
            .options
            .attack_on_assist = on;
        let mut actor = session::pet(42, 99);
        actor.pet_owner = None;
        actor.kind = eq_client_core::SpawnKind::Player;
        actor.name = "Rin".into();
        let mut online = app.world_mut().resource_mut::<OnlineState>();
        session::spawn_entry(&mut online, 42, actor);
        session::news(
            &mut online,
            eq_client_script::control::play::testing::cursor(),
        );
        session::news(&mut online, [target(Some(42))]);
        let revision = online.world().spawn(42).unwrap().revision;
        observe_agent(&mut app);
        let receipt = request(
            &mut app,
            1,
            direct(json!({"kind":"assist","spawn_id":42,"revision":revision})),
        );
        if on {
            assert_eq!(receipt.code, "attack_on_assist");
        } else {
            assert_eq!(receipt.code, "start_queued");
            // Assist requires an empty cursor. The receive pass observes
            // that cursor before the next frame may dispatch the command.
            assert!(rx.try_recv().is_err());
            if change {
                app.world_mut()
                    .resource_mut::<OptionsState>()
                    .options
                    .attack_on_assist = true;
            }
            if clear {
                session::news(
                    &mut app.world_mut().resource_mut::<OnlineState>(),
                    [target(None)],
                );
            }
            frame(&mut app, 10);
            if change || clear {
                assert!(rx.try_recv().is_err());
                assert_eq!(
                    app.world()
                        .resource::<OptionsState>()
                        .options
                        .attack_on_assist,
                    change
                );
                continue;
            }
            let ClientCommand::Social(sent) = rx.try_recv().unwrap() else {
                panic!("expected assist");
            };
            assert_eq!(sent.stamp.session_id, 7);
            assert!(matches!(
                sent.command,
                SocialCommand::Assist { spawn_id: 42 }
            ));
        }
        assert_eq!(
            app.world()
                .resource::<OptionsState>()
                .options
                .attack_on_assist,
            on
        );
        assert!(rx.try_recv().is_err());
    }
}
