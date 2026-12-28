//! Group setup failures use local slots, never account or character names.
use super::*;
use crate::group::diagnostics::Setup;

const QUIET: [(usize, &str); 0] = [];

fn setup(count: &str, flags: &[&str]) -> Setup {
    Setup::new(&launch_args(count, flags).clients(roster_field).unwrap())
}

fn report(setup: &mut Setup, rigs: &[&Rig]) -> Vec<(usize, &'static str)> {
    let mut lines = Vec::new();
    setup.report(rigs.iter().map(|r| &r.host), |slot, reason| {
        lines.push((slot, reason));
    });
    lines
}

fn ready(count: &str, flags: &[&str], index: u32) -> Rig {
    let mut rig = slot(count, flags, index);
    rig.receive(ClientEvent::Progress(ConnectionStage::Ready));
    rig
}

fn show(rig: &mut Rig, name: &str) {
    rig.receive(ClientEvent::World(WorldEvent::Spawns(vec![peer(
        10,
        name,
        SpawnKind::Player,
    )])));
}

#[test]
fn failure_distinguishes_unanswered_invisible_and_missing_workers_once_before_logout() {
    let flags = &["--group"];
    let mut monitor = setup("4", flags);
    let mut leader = ready("4", flags, 1);
    let invited = ready("4", flags, 2);
    let unseen = ready("4", flags, 4);
    show(&mut leader, "Friend");
    poll(
        &mut leader,
        Some(GroupCommand::Invite {
            name: "Friend".into(),
        }),
    );
    assert_eq!(report(&mut monitor, &[&leader, &invited, &unseen]), QUIET);
    leader.tick(120);
    check_camp(&leader.sent);
    let slots = [&leader, &invited, &unseen];
    assert_eq!(
        report(&mut monitor, &slots),
        [
            (2, "invitation queued without observed acceptance"),
            (3, "not logged in to the world"),
            (4, "not in this zone or not uniquely visible"),
        ]
    );
    assert_eq!(report(&mut monitor, &slots), QUIET);
}

#[test]
fn a_full_roster_can_exclude_a_logged_in_slot() {
    let flags = &["--group"];
    let mut leader = ready("2", flags, 1);
    let follower = ready("2", flags, 2);
    members(
        &mut leader,
        "Tester",
        &["One", "Two", "Three", "Four", "Five"],
    );
    leader.tick(120);
    let slots = [&leader, &follower];
    assert!(report(&mut setup("2", flags), &slots).contains(&(2, "group full")));
    let mut completed = setup("2", flags);
    completed.complete();
    assert_eq!(report(&mut completed, &slots), QUIET);
}

#[test]
fn an_external_leader_has_no_local_login_evidence() {
    let flags = &["--group-leader", "Captain"];
    let mut follower = ready("1", flags, 1);
    follower.tick(120);
    assert_eq!(
        report(&mut setup("1", flags), &[&follower]),
        [(1, "leader not in this zone or not uniquely visible"),]
    );
}

#[test]
fn failed_worker_launches_leave_all_slots_unadmitted() {
    assert_eq!(
        report(&mut setup("2", &["--group"]), &[]),
        [
            (1, "not logged in to the world"),
            (2, "not logged in to the world")
        ]
    );
}

#[test]
fn an_unanswered_offer_from_the_watched_leader_is_still_pending() {
    let flags = &["--group-leader", "Captain"];
    let mut follower = ready("1", flags, 1);
    show(&mut follower, "Captain");
    offer(&mut follower, "Captain", 17);
    follower.tick(120);
    assert_eq!(
        report(&mut setup("1", flags), &[&follower]),
        [(1, "leader invitation waiting for acceptance")]
    );
}

#[test]
fn queued_acceptance_does_not_prove_a_join() {
    let flags = &["--group-leader", "Captain"];
    let mut follower = ready("1", flags, 1);
    show(&mut follower, "Captain");
    offer(&mut follower, "Captain", 17);
    poll(
        &mut follower,
        Some(GroupCommand::Follow {
            inviter: "Captain".into(),
            invitation_id: InvitationId::new(17),
        }),
    );
    follower.tick(120);
    assert_eq!(
        report(&mut setup("1", flags), &[&follower]),
        [(1, "acceptance queued without roster confirmation"),]
    );
}
