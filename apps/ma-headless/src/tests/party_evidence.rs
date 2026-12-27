use super::{Duration, GroupUpdate, camp, group, invite, json, offer, player, ready, selected};

#[test]
fn only_the_expected_peer_in_a_received_roster_confirms_an_invitation() {
    let mut rig = ready(true);
    player(&mut rig, 5);
    selected(&mut rig, Some(5), 1);
    let doc = invite(&rig.poll(), 1);
    rig.request(&doc);
    rig.sent.try_recv().unwrap();
    rig.now += Duration::from_secs(11);
    let stale = rig.poll();
    let repeat = invite(&stale, 2);
    assert_eq!(
        rig.request(&repeat)["last_request"]["code"],
        "group_pending"
    );
    assert_eq!(stale["agent"]["group_operation"]["outcome"], "uncertain");
    group(
        &mut rig,
        GroupUpdate::Joined {
            member: "Else".into(),
        },
    );
    assert_eq!(
        rig.poll()["agent"]["group_operation"]["outcome"],
        "uncertain"
    );
    group(
        &mut rig,
        GroupUpdate::Joined {
            member: "rIN".into(),
        },
    );
    let joined = rig.poll();
    assert_eq!(
        joined["agent"]["group_operation"],
        json!({"run_id":1,"outcome":"observed"})
    );
    let again = invite(&joined, 3);
    assert_eq!(
        rig.request(&again)["last_request"]["code"],
        "already_grouped"
    );
    assert!(rig.sent.try_recv().is_err());
}

#[test]
fn following_is_not_membership_and_another_request_id_cannot_repeat_it() {
    let mut rig = ready(true);
    offer(&mut rig, 7);
    let mut doc = camp(&rig.poll(), 1);
    doc["action"] = json!({"kind":"group_accept","invitation_id":7});
    rig.request(&doc);
    rig.sent.try_recv().unwrap();
    doc["id"] = json!(2);
    assert_eq!(rig.request(&doc)["last_request"]["code"], "group_pending");
    group(&mut rig, declined("Rin"));
    group(
        &mut rig,
        GroupUpdate::Following {
            inviter: "Rin".into(),
        },
    );
    assert_eq!(
        rig.poll()["agent"]["group_operation"]["outcome"],
        "submitted"
    );
    group(
        &mut rig,
        GroupUpdate::Members {
            leader: "Rin".into(),
            members: vec!["Rin".into()],
        },
    );
    assert_eq!(
        rig.poll()["agent"]["group_operation"]["outcome"],
        "observed"
    );
    assert!(rig.sent.try_recv().is_err());
}

fn declined(member: &str) -> GroupUpdate {
    GroupUpdate::Declined {
        member: member.into(),
        reason: 0,
    }
}

#[test]
fn only_a_fresh_matching_decline_can_fail_an_outgoing_invitation() {
    let mut rig = ready(true);
    player(&mut rig, 5);
    selected(&mut rig, Some(5), 1);
    let doc = invite(&rig.poll(), 1);
    group(&mut rig, declined("Rin"));
    let pending = rig.request(&doc);
    rig.sent.try_recv().unwrap();
    assert_eq!(pending["agent"]["group_operation"]["outcome"], "submitted");
    group(&mut rig, declined("Else"));
    assert_eq!(
        rig.poll()["agent"]["group_operation"]["outcome"],
        "submitted"
    );
    group(&mut rig, declined("rIN"));
    group(&mut rig, declined("Else"));
    let failed = rig.poll();
    assert_eq!(
        failed["agent"]["group_operation"],
        json!({"run_id":1,"outcome":"failed"})
    );
    rig.now += Duration::from_secs(11);
    let replay = rig.request(&doc);
    assert_eq!(
        replay["agent"]["group_operation"],
        failed["agent"]["group_operation"]
    );
    assert!(rig.sent.try_recv().is_err());

    // A new operator request has its own evidence boundary.
    let next = invite(&replay, 2);
    let fresh = rig.request(&next);
    rig.sent.try_recv().unwrap();
    assert_eq!(
        fresh["agent"]["group_operation"],
        json!({"run_id":2,"outcome":"submitted"})
    );
}

#[test]
fn a_decline_after_the_deadline_cannot_authorize_another_invitation() {
    let mut rig = ready(true);
    player(&mut rig, 5);
    selected(&mut rig, Some(5), 1);
    let doc = invite(&rig.poll(), 1);
    rig.request(&doc);
    rig.sent.try_recv().unwrap();
    rig.now += Duration::from_secs(10);
    group(&mut rig, declined("Rin"));
    let late = rig.poll();
    assert_eq!(late["agent"]["group_operation"]["outcome"], "uncertain");
    let retry = invite(&late, 2);
    assert_eq!(rig.request(&retry)["last_request"]["code"], "group_pending");
    assert!(rig.sent.try_recv().is_err());
}
