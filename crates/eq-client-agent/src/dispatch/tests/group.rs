//! Group command handoff through validation, outbox, SDK updates and settlement.
use super::*;
use crate::{ActionOutcome, ConfirmationKind, SocialAction};
use eq_client_core::group::{GroupCommand, InvitationId, InvitationKind};

fn solo() -> Scene {
    let mut s = Scene::new();
    s.apply(members(&[])).unwrap();
    assert!(s.world.group().is_none());
    s
}

fn members(names: &[&str]) -> WorldEvent {
    WorldEvent::Group(GroupUpdate::Members {
        leader: names.first().copied().unwrap_or_default().into(),
        members: names.iter().map(|name| (*name).into()).collect(),
    })
}

fn offer(id: u64) -> WorldEvent {
    WorldEvent::Group(GroupUpdate::Invited {
        inviter: "Rin".into(),
        player: "Example".into(),
        kind: InvitationKind::Initial,
        id: InvitationId::new(id),
    })
}

fn invite(s: &Scene) -> SocialAction {
    SocialAction::GroupInvite {
        spawn_id: 22,
        revision: s.world.spawn(22).unwrap().revision,
    }
}

fn other_player(s: &mut Scene) -> SocialAction {
    let mut other = npc(23);
    other.kind = SpawnKind::Player;
    other.name = "Tavi".into();
    s.apply(WorldEvent::Spawns(vec![other])).unwrap();
    SocialAction::GroupInvite {
        spawn_id: 23,
        revision: s.world.spawn(23).unwrap().revision,
    }
}

fn inviting(name: &str) -> WorldEvent {
    WorldEvent::Group(GroupUpdate::Inviting {
        player: name.into(),
    })
}

fn declined(name: &str) -> WorldEvent {
    WorldEvent::Group(GroupUpdate::Declined {
        member: name.into(),
        reason: 0,
    })
}

fn send(s: &mut Scene, tick: u64, action: SocialAction) -> Stage {
    let obs = s.view();
    let mut intent = AgentIntent::default();
    intent.social.push(action);
    let mut frame = s.state.frame(
        &mut s.world,
        &mut s.owner,
        &s.queue,
        s.context,
        s.epoch,
        &mut s.motion,
    );
    let results = s
        .arbiter
        .dispatch(tick, &obs, &obs, intent, &mut frame)
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].head, ActionHead::Social);
    results[0].stage.clone()
}

fn submission(s: &mut Scene, event: WorldEvent, tick: u64) {
    let receipt = s.apply(event).unwrap().unwrap();
    let live = s.view();
    assert_eq!(
        receipt.settle(&mut s.arbiter, &live),
        Some(ActionOutcome {
            origin_tick_id: tick,
            head: ActionHead::Social,
            stage: Stage::Confirmed(ConfirmationKind::SocialSubmitted),
        })
    );
}

#[test]
fn independent_invites_settle_out_of_order_and_only_release_the_matching_peer() {
    let mut s = solo();
    let rin = invite(&s);
    let tavi = other_player(&mut s);
    assert_eq!(send(&mut s, 1, rin.clone()), Stage::Sent { command_seq: 1 });
    assert_eq!(
        send(&mut s, 2, tavi.clone()),
        Stage::Sent { command_seq: 2 }
    );
    submission(&mut s, inviting("tAVI"), 2);
    assert!(s.apply(inviting("Tavi")).unwrap().is_none());
    submission(&mut s, inviting("Rin"), 1);
    s.apply(declined("RIN")).unwrap();
    assert_eq!(send(&mut s, 3, tavi), Stage::Rejected(Why::ControlRevoked));
    assert_eq!(send(&mut s, 4, rin), Stage::Sent { command_seq: 3 });
    assert_eq!(s.queue.sent.borrow().len(), 3);
}

#[test]
fn one_roster_can_clear_two_invitation_guards_without_confirming_either_send() {
    let mut s = solo();
    let rin = invite(&s);
    let tavi = other_player(&mut s);
    assert_eq!(send(&mut s, 1, rin), Stage::Sent { command_seq: 1 });
    assert_eq!(send(&mut s, 2, tavi), Stage::Sent { command_seq: 2 });
    assert!(s.apply(members(&["Rin", "Tavi"])).unwrap().is_none());
    assert!(s.owner.group_idle());
    assert!(s.apply(inviting("Rin")).unwrap().is_none());
    assert!(s.apply(inviting("Tavi")).unwrap().is_none());
    let expired = s.arbiter.expire(s.context.stamp.created, Duration::ZERO);
    assert_eq!(expired.len(), 2);
    assert_eq!(expired[0].origin_tick_id, 1);
    assert_eq!(expired[1].origin_tick_id, 2);
    assert!(
        expired
            .iter()
            .all(|outcome| outcome.stage == Stage::TimedOut)
    );
}

#[test]
fn unanswered_invitation_cannot_block_an_incoming_accept_or_decline() {
    for accept in [true, false] {
        let mut s = solo();
        let tavi = other_player(&mut s);
        assert_eq!(
            send(&mut s, 1, tavi.clone()),
            Stage::Sent { command_seq: 1 }
        );
        submission(&mut s, inviting("Tavi"), 1);
        let now = s.context.stamp.created + Duration::from_secs(5);
        s.owner.expire(now, Duration::ZERO);
        assert_eq!(
            s.arbiter.expire(now, Duration::ZERO),
            [] as [ActionOutcome; 0]
        );
        assert_eq!(send(&mut s, 2, tavi), Stage::Rejected(Why::ControlRevoked));
        s.apply(offer(8)).unwrap();
        let (answer, progress) = if accept {
            (
                SocialAction::GroupAccept { invitation_id: 8 },
                GroupUpdate::Following {
                    inviter: "Rin".into(),
                },
            )
        } else {
            (
                SocialAction::GroupDecline { invitation_id: 8 },
                GroupUpdate::Declining {
                    inviter: "Rin".into(),
                },
            )
        };
        assert_eq!(
            send(&mut s, 3, answer.clone()),
            Stage::Sent { command_seq: 2 }
        );
        assert_eq!(
            send(&mut s, 4, answer),
            Stage::Rejected(Why::ControlRevoked)
        );
        assert!(s.apply(inviting("Tavi")).unwrap().is_none());
        submission(&mut s, WorldEvent::Group(progress), 3);
        assert_eq!(
            s.arbiter.expire(now, Duration::ZERO),
            [] as [ActionOutcome; 0]
        );
        assert_eq!(s.queue.sent.borrow().len(), 2);
    }
}

#[test]
fn timed_out_invite_cannot_steal_or_cancel_an_answer_to_the_same_player() {
    let mut s = solo();
    let rin = invite(&s);
    assert_eq!(send(&mut s, 1, rin.clone()), Stage::Sent { command_seq: 1 });
    let now = s.context.stamp.created + Duration::from_secs(5);
    s.owner.expire(now, Duration::ZERO);
    assert_eq!(
        s.arbiter.expire(now, Duration::ZERO),
        [ActionOutcome {
            origin_tick_id: 1,
            head: ActionHead::Social,
            stage: Stage::TimedOut,
        }]
    );
    s.apply(offer(8)).unwrap();
    assert_eq!(
        send(&mut s, 2, SocialAction::GroupDecline { invitation_id: 8 }),
        Stage::Sent { command_seq: 2 }
    );
    assert!(s.apply(inviting("Rin")).unwrap().is_none());
    submission(
        &mut s,
        WorldEvent::Group(GroupUpdate::Declining {
            inviter: "Rin".into(),
        }),
        2,
    );
    assert_eq!(send(&mut s, 3, rin), Stage::Rejected(Why::ControlRevoked));
    assert_eq!(
        s.arbiter.expire(now, Duration::ZERO),
        [] as [ActionOutcome; 0]
    );
    assert_eq!(s.queue.sent.borrow().len(), 2);
}

#[test]
fn overlapping_native_invites_quarantine_only_the_ambiguous_name() {
    let mut s = solo();
    let rin = invite(&s);
    let tavi = other_player(&mut s);
    assert_eq!(send(&mut s, 1, rin.clone()), Stage::Sent { command_seq: 1 });
    let command = ClientCommand::Group(
        s.context
            .stamp
            .on(GroupCommand::Invite { name: "rIN".into() }),
    );
    s.state.external_sent(&s.world, &mut s.owner, &command);
    assert_eq!(send(&mut s, 2, tavi), Stage::Sent { command_seq: 2 });
    assert!(s.apply(inviting("Rin")).unwrap().is_none());
    submission(&mut s, inviting("Tavi"), 2);
    assert_eq!(send(&mut s, 3, rin), Stage::Rejected(Why::ControlRevoked));
    let expired = s.arbiter.expire(s.context.stamp.created, Duration::ZERO);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].origin_tick_id, 1);
    assert_eq!(expired[0].stage, Stage::TimedOut);
}

#[test]
fn worker_progress_is_not_membership_and_only_a_fresh_decline_releases_the_invite() {
    let mut s = solo();
    let ask = invite(&s);
    s.apply(declined("Rin")).unwrap();
    s.queue.busy = true;
    assert_eq!(
        send(&mut s, 1, ask.clone()),
        Stage::Rejected(Why::QueueFull)
    );
    assert!(s.owner.group_idle());
    s.queue.busy = false;
    assert_eq!(send(&mut s, 2, ask.clone()), Stage::Sent { command_seq: 1 });
    assert!(s.apply(inviting("Other")).unwrap().is_none());
    assert!(s.apply(declined("Rin")).unwrap().is_none());
    assert_eq!(
        send(&mut s, 3, ask.clone()),
        Stage::Rejected(Why::ControlRevoked)
    );
    submission(&mut s, inviting("Rin"), 2);
    assert!(s.world.group().is_none());
    assert!(s.apply(inviting("Rin")).unwrap().is_none());
    assert!(s.apply(declined("Other")).unwrap().is_none());
    assert_eq!(
        send(&mut s, 4, ask.clone()),
        Stage::Rejected(Why::ControlRevoked)
    );
    assert_eq!(s.queue.sent.borrow().len(), 1);
    assert!(s.apply(declined("rIN")).unwrap().is_none());
    assert_eq!(send(&mut s, 5, ask), Stage::Sent { command_seq: 2 });
}

#[test]
fn a_follow_requires_its_own_offer_and_only_a_matching_roster_releases_it() {
    let mut s = solo();
    s.apply(offer(8)).unwrap();
    let accept = SocialAction::GroupAccept { invitation_id: 8 };
    assert_eq!(
        send(&mut s, 1, accept.clone()),
        Stage::Sent { command_seq: 1 }
    );
    assert_eq!(
        send(&mut s, 2, accept),
        Stage::Rejected(Why::ControlRevoked)
    );
    s.epoch = None;
    submission(
        &mut s,
        WorldEvent::Group(GroupUpdate::Following {
            inviter: "Rin".into(),
        }),
        1,
    );
    assert!(s.world.group().is_none() && !s.owner.group_idle());
    s.apply(members(&["Other"])).unwrap();
    assert!(!s.owner.group_idle());
    s.apply(members(&["Other", "RIN"])).unwrap();
    assert!(s.owner.group_idle());
}

#[test]
fn a_later_offer_replaces_the_follow_without_reusing_its_sequence() {
    let mut s = solo();
    s.apply(offer(8)).unwrap();
    let accept = SocialAction::GroupAccept { invitation_id: 8 };
    assert_eq!(
        send(&mut s, 1, accept.clone()),
        Stage::Sent { command_seq: 1 }
    );
    submission(
        &mut s,
        WorldEvent::Group(GroupUpdate::Following {
            inviter: "Rin".into(),
        }),
        1,
    );
    s.apply(offer(9)).unwrap();
    assert_eq!(send(&mut s, 2, accept), Stage::Rejected(Why::StaleRevision));
    let decline = SocialAction::GroupDecline { invitation_id: 9 };
    assert_eq!(send(&mut s, 3, decline), Stage::Sent { command_seq: 2 });
    submission(
        &mut s,
        WorldEvent::Group(GroupUpdate::Declining {
            inviter: "Rin".into(),
        }),
        3,
    );
    assert!(s.owner.group_idle());
}

#[test]
fn timeout_and_late_decline_do_not_rearm_or_revive_an_invitation() {
    let mut s = solo();
    let ask = invite(&s);
    assert_eq!(send(&mut s, 1, ask.clone()), Stage::Sent { command_seq: 1 });
    let now = s.context.stamp.created + Duration::from_secs(5);
    s.owner.expire(now, Duration::ZERO);
    let expired = s.arbiter.expire(now, Duration::ZERO);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].stage, Stage::TimedOut);
    assert!(s.apply(inviting("Rin")).unwrap().is_none());
    s.apply(declined("Rin")).unwrap();
    assert_eq!(send(&mut s, 2, ask), Stage::Rejected(Why::ControlRevoked));
    assert!(s.apply(members(&["Rin"])).unwrap().is_none());
    assert!(s.owner.group_idle());
    assert_eq!(s.queue.sent.borrow().len(), 1);
}

#[test]
fn overlapping_manual_input_or_actor_reuse_prevents_false_confirmation() {
    for overlap in [true, false] {
        let mut s = solo();
        let ask = invite(&s);
        assert_eq!(send(&mut s, 1, ask), Stage::Sent { command_seq: 1 });
        if overlap {
            let cmd = ClientCommand::Group(
                s.context
                    .stamp
                    .on(GroupCommand::Invite { name: "Rin".into() }),
            );
            s.state.external_sent(&s.world, &mut s.owner, &cmd);
        } else {
            let replacement = s.world.spawn(22).unwrap().state.clone();
            s.apply(WorldEvent::Spawns(vec![replacement])).unwrap();
        }
        assert!(s.apply(inviting("Rin")).unwrap().is_none());
        s.apply(members(&["Rin"])).unwrap();
        assert!(!s.owner.group_idle());
        let mut player = s.world.player().unwrap().clone();
        player.spawn_id = 11;
        s.apply(WorldEvent::Entered {
            session_id: 3,
            choices: vec![],
            capabilities: vec![],
            zone: "arena".into(),
            zone_id: 0,
            far_clip: None,
            player: Box::new(player),
            server: eq_client_core::server_rules::Server::EqEmu,
        })
        .unwrap();
        assert!(s.owner.group_idle());
    }
}
