use super::*;

fn members() -> [Member; 2] {
    ["Cleric", "Wizard"].map(|name| Member {
        place: u8::from(name == "Wizard"),
        name: name.to_owned(),
        caster: true,
        binding: if name == "Wizard" { (8, 3) } else { (9, 1) },
    })
}

const TEAM: &[(&str, bool)] = &[("Cleric", true)];

#[test]
fn accepts_only_the_whole_displayed_group_line_from_a_current_player() {
    let now = Instant::now();
    let roster = members();
    let mut s = Signals::default();
    for channel in [ChatChannel::Say, ChatChannel::Tell] {
        s.listen(&roster, channel, "Cleric", "oom", now);
    }
    for name in ["an_orc", "Stranger"] {
        s.listen(
            &roster,
            ChatChannel::Group,
            name,
            "low mana, hold pulls",
            now,
        );
    }
    for _ in 0..10 {
        s.listen(&roster, ChatChannel::Group, "Cleric", "almost oom", now);
    }
    assert_eq!(s.unmatched.len(), 8);
    assert!(s.heard.is_empty());
    s.listen(&roster, ChatChannel::Group, "Wizard", "LoM", now);
    assert!(s.permits(now, false, TEAM, &roster));
    s.listen(
        &roster,
        ChatChannel::Group,
        "cleric",
        "  LOW MANA, hold pulls ",
        now,
    );
    assert!(!s.permits(now, false, TEAM, &roster));
}

#[test]
fn repeat_refreshes_the_lease_but_death_departure_and_replacement_clear_it() {
    let mut s = Signals::default();
    let now = Instant::now();
    let mut roster = members();
    let at = |seconds| now + Duration::from_secs(seconds);
    for t in [0, 30] {
        s.listen(&roster, ChatChannel::Group, "Cleric", "oom", at(t));
    }
    assert!(!s.permits(at(119), false, TEAM, &roster));
    assert!(s.permits(at(120), false, TEAM, &roster));
    s.listen(&roster, ChatChannel::Group, "Cleric", "oom", at(121));
    assert!(!s.permits(at(122), false, TEAM, &roster[1..]));
    assert!(s.heard.is_empty());
    assert!(s.permits(at(123), false, TEAM, &roster));
    s.listen(&roster, ChatChannel::Group, "Cleric", "oom", at(124));
    roster[0].binding.1 += 1;
    assert!(s.permits(at(125), false, TEAM, &roster));
}

#[test]
fn hard_pulls_need_fresh_agent_replies_and_allow_silent_people_after_five_seconds() {
    let mut s = Signals::default();
    let now = Instant::now();
    let roster = members();
    let at = |seconds| now + Duration::from_secs(seconds);
    s.listen(&roster, ChatChannel::Group, "Cleric", "ready", now);
    assert!(!s.permits(at(1), true, TEAM, &roster));
    assert_eq!(s.outgoing(at(1), None, (50, 90), false), Some(Kind::Check));
    s.sent(Kind::Check, at(1));
    assert!(!s.permits(at(6), true, TEAM, &roster));
    let human = &[("Cleric", false)];
    s.sent(Kind::Check, at(11));
    assert!(!s.permits(at(15), true, human, &roster));
    assert!(s.permits(at(16), true, human, &roster));
    s.listen(&roster, ChatChannel::Group, "Cleric", "lom", at(17));
    s.sent(Kind::Check, at(21));
    s.listen(&roster, ChatChannel::Group, "Cleric", "ready", at(22));
    assert!(s.permits(at(22), true, TEAM, &roster));
}

#[test]
fn one_sender_spaces_checks_answers_and_repeats_and_waits_for_the_pull() {
    let mut s = Signals::default();
    let now = Instant::now();
    let at = |seconds| now + Duration::from_secs(seconds);
    let band = (30, 80);
    assert_eq!(s.outgoing(now, Some(29), band, true), None);
    assert_eq!(s.outgoing(now, Some(29), band, false), Some(Kind::Low));
    s.sent(Kind::Low, now);
    assert_eq!(s.outgoing(at(29), Some(60), band, false), None);
    assert_eq!(s.outgoing(at(30), Some(60), band, false), Some(Kind::Low));
    s.sent(Kind::Low, at(30));
    assert_eq!(s.outgoing(at(39), Some(80), band, false), None);
    assert_eq!(s.outgoing(at(40), Some(80), band, false), Some(Kind::Ready));
    s.sent(Kind::Ready, at(40));
    s.listen(
        &members(),
        ChatChannel::Group,
        "Cleric",
        "mana check",
        at(49),
    );
    assert_eq!(s.outgoing(at(49), Some(100), band, false), None);
    assert_eq!(
        s.outgoing(at(50), Some(100), band, false),
        Some(Kind::Ready)
    );
}

#[test]
fn the_source_does_not_change_what_a_signal_closes() {
    let now = Instant::now();
    let roster = members();
    let mut s = Signals::default();
    s.listen(&roster, ChatChannel::Group, "Cleric", "oom", now);
    s.listen(&roster, ChatChannel::Group, "Cleric", "mana check", now);
    assert!(!s.permits(now, false, TEAM, &roster));
    let mut ready = parse(&roster[0], ChatChannel::Group, "ready", now).unwrap();
    ready.origin = Origin::Interpreted;
    s.accept(ready);
    assert!(s.permits(now, false, TEAM, &roster));
}

#[test]
fn mana_questions_get_an_answer_without_marking_the_speaker_low() {
    let now = Instant::now();
    let roster = members();
    for question in [
        "oom?",
        "lom?",
        "mana?",
        "are you oom",
        "are you oom?",
        "you oom",
        "you oom?",
    ] {
        for (mana, answer) in [(90, Kind::Ready), (10, Kind::Low)] {
            let mut s = Signals::default();
            s.listen(&roster, ChatChannel::Group, "Cleric", question, now);
            assert!(s.permits(now, false, TEAM, &roster), "{question}");
            assert_eq!(s.outgoing(now, Some(mana), (50, 90), false), Some(answer));
        }
    }
}

#[test]
fn an_essential_warrior_never_delays_a_hard_pull() {
    let now = Instant::now();
    let mut s = Signals::default();
    let mut roster = members();
    roster[0].name = "Warrior".into();
    roster[0].caster = has_mana(Some(1));
    assert!(s.permits(now, true, &[("Warrior", true)], &roster));
    assert!(!s.asking);
    roster[1].caster = has_mana(Some(12));
    assert!(!s.permits(now, true, &[("Warrior", true), ("Wizard", true)], &roster));
    s.sent(Kind::Check, now);
    s.listen(
        &roster,
        ChatChannel::Group,
        "Wizard",
        "ready",
        now + Duration::from_secs(1),
    );
    assert!(s.permits(
        now + Duration::from_secs(1),
        true,
        &[("Warrior", true), ("Wizard", true)],
        &roster
    ));
}

#[test]
fn unmatched_lines_expire_while_the_sender_is_still_present() {
    let now = Instant::now();
    let mut s = Signals::default();
    let roster = members();
    s.listen(&roster, ChatChannel::Group, "Cleric", "almost ready", now);
    s.refresh(&roster, now + Duration::from_secs(89));
    assert_eq!(s.unmatched.len(), 1);
    s.refresh(&roster, now + Duration::from_secs(90));
    assert!(s.unmatched.is_empty());
}

#[test]
fn inc_keeps_a_multiword_name_and_does_not_answer_a_mana_check() {
    let roster = members();
    let now = Instant::now();
    let mut s = Signals::default();
    s.sent(Kind::Check, now);
    s.listen(&roster, ChatChannel::Group, "Cleric", "incidental", now);
    s.listen(&roster, ChatChannel::Tell, "Cleric", "inc a patrol", now);
    s.listen(&roster, ChatChannel::Group, "Guest", "inc a patrol", now);
    assert!(s.heard.is_empty());
    s.listen(&roster, ChatChannel::Group, "Cleric", "INC a patrol", now);
    assert_eq!(s.heard[0].kind, Kind::Incoming);
    assert_eq!(s.heard[0].argument.as_deref(), Some("a patrol"));
    assert!(!s.permits(now, true, TEAM, &roster));
    s.listen(&roster, ChatChannel::Group, "Cleric", "inc", now);
    assert!(s.heard[0].argument.is_none());
    s.refresh(&roster, now + Duration::from_secs(60));
    assert!(s.heard.is_empty());
}

#[test]
fn an_incoming_call_shares_the_chat_budget_and_cannot_outlive_the_pull() {
    let now = Instant::now();
    let mut s = Signals::default();
    s.sent(Kind::Check, now);
    s.incoming = Some(("a patrol".into(), now + Duration::from_secs(15)));
    assert_eq!(
        s.outgoing(now + Duration::from_secs(9), None, (50, 80), true),
        None
    );
    assert_eq!(
        s.outgoing(now + Duration::from_secs(10), None, (50, 80), true),
        Some(Kind::Incoming)
    );
    assert_eq!(
        s.outgoing(now + Duration::from_secs(11), None, (50, 80), false),
        None
    );
    assert!(s.incoming.is_none());
}
