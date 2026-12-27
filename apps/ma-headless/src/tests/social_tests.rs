//! Real retained status and outbox checks for the social actions.
use super::{Rig, attack::selected, camp, entered};
use eq_client_core::{
    Capability, ClientCommand, OutboundChat, WorldEvent,
    chat::ChatCommand,
    group::{GroupCommand, GroupUpdate, InvitationId, InvitationKind},
};
use eq_network::client::{ClientEvent, ConnectionStage};
use serde_json::{Value, json};

fn ready() -> Rig {
    let mut rig = Rig::new();
    let mut admission = entered(7);
    if let ClientEvent::World(WorldEvent::Entered { capabilities, .. }) = &mut admission {
        capabilities.extend([
            Capability::Grouping,
            Capability::Talking,
            Capability::Targeting,
        ]);
    }
    rig.host.receive(admission, rig.now);
    rig.host
        .receive(ClientEvent::Progress(ConnectionStage::Ready), rig.now);
    rig
}

fn group(rig: &mut Rig, update: GroupUpdate) {
    rig.host
        .receive(ClientEvent::World(WorldEvent::Group(update)), rig.now);
}

fn roster(rig: &mut Rig, leader: &str) {
    group(
        rig,
        GroupUpdate::Members {
            leader: leader.into(),
            members: vec!["Rin".into(), "Kai".into()],
        },
    );
}

fn request(rig: &mut Rig, status: &Value, id: u64, action: Value) -> Value {
    let mut doc = camp(status, id);
    doc["action"] = action;
    rig.request(&doc)
}

fn accepted(status: &Value) {
    assert_eq!(status["last_request"]["outcome"], "accepted");
    assert_eq!(status["run"]["evidence"], "local_queue");
}

#[test]
fn stale_group_chat_and_leave_cannot_follow_a_leader_change() {
    let mut rig = ready();
    roster(&mut rig, "Rin");
    let old = rig.poll();
    roster(&mut rig, "Kai");
    let leave = json!({"kind":"group_leave"});
    let chat = json!({"kind":"group_chat","text":"ready"});
    for (id, action) in [(1, leave.clone()), (2, chat.clone())] {
        let status = request(&mut rig, &old, id, action);
        assert_eq!(status["last_request"]["outcome"], "rejected");
        assert!(rig.sent.try_recv().is_err());
    }
    let current = rig.poll();
    accepted(&request(&mut rig, &current, 3, chat));
    let ClientCommand::Chat(sent) = rig.sent.try_recv().unwrap() else {
        panic!("expected group chat");
    };
    assert_eq!(sent.stamp.session_id, 7);
    assert!(matches!(sent.command, ChatCommand::InAdmission {
        message: OutboundChat::Group(text), ..
    } if text == "ready"));
    let current = rig.poll();
    accepted(&request(&mut rig, &current, 4, leave));
    let ClientCommand::Group(sent) = rig.sent.try_recv().unwrap() else {
        panic!("expected leave");
    };
    assert_eq!(sent.command, GroupCommand::Disband);
}

#[test]
fn leave_never_becomes_disband_and_disband_never_removes_a_target() {
    let mut rig = ready();
    roster(&mut rig, "Rin");
    let old = rig.poll();
    roster(&mut rig, "Example");
    selected(&mut rig, None, 1);
    let refused = request(&mut rig, &old, 1, json!({"kind":"group_leave"}));
    assert_eq!(refused["last_request"]["outcome"], "rejected");
    let clear = rig.poll();
    selected(&mut rig, Some(9), 2);
    let disband = json!({"kind":"group_disband"});
    let refused = request(&mut rig, &clear, 2, disband.clone());
    assert_eq!(refused["last_request"]["outcome"], "rejected");
    assert!(rig.sent.try_recv().is_err());
    selected(&mut rig, None, 3);
    let current = rig.poll();
    accepted(&request(&mut rig, &current, 3, disband));
    let ClientCommand::Group(sent) = rig.sent.try_recv().unwrap() else {
        panic!("expected disband");
    };
    assert_eq!(sent.command, GroupCommand::Disband);
}

#[test]
fn decline_cannot_answer_a_replacement_offer_or_guess_its_identity() {
    let mut rig = ready();
    let offer = |id| GroupUpdate::Invited {
        inviter: "Rin".into(),
        player: "Example".into(),
        id: InvitationId::new(id),
        kind: InvitationKind::Existing,
    };
    group(&mut rig, offer(7));
    let old = rig.poll();
    group(
        &mut rig,
        GroupUpdate::Declining {
            inviter: "Rin".into(),
        },
    );
    group(&mut rig, offer(8));
    let decline = |id| json!({"kind":"group_decline","invitation_id":id});
    for (id, offer_id) in [(1, 7), (2, 8)] {
        let refused = request(&mut rig, &old, id, decline(offer_id));
        assert_eq!(refused["last_request"]["outcome"], "rejected");
        assert!(rig.sent.try_recv().is_err());
    }
    let current = rig.poll();
    accepted(&request(&mut rig, &current, 3, decline(8)));
    let ClientCommand::Group(sent) = rig.sent.try_recv().unwrap() else {
        panic!("expected decline");
    };
    assert_eq!(
        sent.command,
        GroupCommand::Decline {
            inviter: "Rin".into(),
            invitation_id: InvitationId::new(8),
        }
    );
}
