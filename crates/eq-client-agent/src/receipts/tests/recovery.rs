use super::*;

const TIMEOUT: Duration = Duration::from_secs(2);

fn receive(scene: &mut Scene, now: Instant, event: WorldEvent) -> Option<Receipt> {
    let update = WorldUpdate::Game(event);
    let changes = scene.w.apply(&update, now, &NoSpells);
    scene.book.observe(&scene.w, &update, &changes, now)
}

fn posture(posture: PostureState) -> WorldEvent {
    WorldEvent::Posture {
        spawn_id: 7,
        posture,
    }
}

#[test]
fn redundant_stand_does_not_claim_the_next_twenty_posture_changes() {
    let mut s = Scene::new();
    let _ = s.receive(posture(PostureState::Standing));
    s.posture(None, Posture::Standing);
    for seq in 1..=20 {
        let (press, state) = if seq % 2 == 1 {
            (Posture::Sitting, PostureState::Sitting)
        } else {
            (Posture::Standing, PostureState::Standing)
        };
        s.posture(Some(seq), press);
        assert_eq!(s.receive(posture(state)).unwrap().seq, seq);
    }
}

#[test]
fn rapid_posture_changes_cannot_confirm_each_other_and_recover_after_quiet() {
    let mut s = Scene::new();
    let _ = s.receive(posture(PostureState::Standing));
    s.posture(Some(1), Posture::Sitting);
    s.posture(None, Posture::Standing);
    let now = Instant::now();
    assert!(receive(&mut s, now, posture(PostureState::Sitting)).is_none());
    let late = now + TIMEOUT;
    assert!(receive(&mut s, late, posture(PostureState::Standing)).is_none());
    s.book.expire(late + 2 * TIMEOUT, TIMEOUT);
    s.posture(Some(2), Posture::Sitting);
    assert_eq!(s.receive(posture(PostureState::Sitting)).unwrap().seq, 2);
}

#[test]
fn delayed_skill_answers_extend_quiet_without_confirming_a_later_command() {
    for overlap in [false, true] {
        let mut s = Scene::new();
        let request = s.select(1, Some(42));
        let _ = s.receive(answer(1, request, 1, Some(42))).unwrap();
        s.skill(Some(2), Ability::Kick);
        if overlap {
            s.skill(None, Ability::Kick);
        }
        let now = Instant::now() + TIMEOUT;
        s.book.expire(now, TIMEOUT);
        let late = now + TIMEOUT;
        assert!(receive(&mut s, late, used(Ability::Kick)).is_none());
        let before = late + Duration::from_millis(3_999);
        s.book.expire(before, TIMEOUT);
        assert!(!matches!(s.book.skill, Lane::Idle));
        let answer = skill_refused(1, Some(124));
        assert!(receive(&mut s, before, answer).is_none());
        s.book.expire(before + TIMEOUT, TIMEOUT);
        assert!(!matches!(s.book.skill, Lane::Idle));
        let recovered = before + 2 * TIMEOUT;
        s.book.expire(recovered, TIMEOUT);
        s.skill(Some(3), Ability::Taunt);
        assert_eq!(
            receive(&mut s, recovered, used(Ability::Taunt))
                .unwrap()
                .seq,
            3
        );
    }
}

#[test]
fn late_assist_cannot_select_or_reopen_early_but_a_new_request_can_succeed() {
    let mut s = Scene::new();
    s.assist(Some(1));
    let expired = Instant::now() + TIMEOUT;
    s.book.expire(expired, TIMEOUT);
    assert!(!s.book.assist_idle());
    let named = || WorldEvent::Assisted(Assisted { target: Some(42) });
    let late = expired + TIMEOUT;
    assert!(receive(&mut s, late, named()).is_none());
    s.book.expire(late + Duration::from_millis(3_999), TIMEOUT);
    assert!(!s.book.assist_idle());
    s.book.expire(late + 2 * TIMEOUT, TIMEOUT);
    assert!(s.book.assist_idle());
    s.assist(Some(2));
    let receipt = receive(&mut s, late + 2 * TIMEOUT, named()).unwrap();
    assert_eq!(receipt.seq, 2);
    assert!(matches!(receipt.event, ReceiptEvent::AssistCandidate(_)));
}

#[test]
fn a_late_consider_needs_new_worker_progress_after_recovery() {
    let mut s = Scene::new();
    let progress = || submitted(CombatRequest::Consider { target_id: 42 });
    s.consider(7);
    let expired = Instant::now() + TIMEOUT;
    s.book.expire(expired, TIMEOUT);
    let late = expired + TIMEOUT;
    assert!(receive(&mut s, late, progress()).is_none());
    s.book.expire(late + TIMEOUT, TIMEOUT);
    assert!(!s.book.consider_idle(42));
    assert!(s.book.consider_idle(22));
    let now = late + 2 * TIMEOUT;
    s.book.expire(now, TIMEOUT);
    assert!(s.book.consider_idle(42));
    s.consider(8);
    assert!(receive(&mut s, now, progress()).is_none());
    assert_eq!(receive(&mut s, now, consideration()).unwrap().seq, 8);
}

#[test]
fn a_zero_timeout_discards_the_pending_assist_without_waiving_the_quiet_interval() {
    let mut s = Scene::new();
    s.assist(Some(1));
    let now = Instant::now();
    s.book.expire(now, Duration::ZERO);
    s.book.expire(now + TIMEOUT, Duration::ZERO);
    assert!(!s.book.assist_idle());
    s.book.expire(now + 2 * TIMEOUT, Duration::ZERO);
    assert!(s.book.assist_idle());
}
