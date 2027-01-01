use super::*;
use eq_client_assets::spells::Mechanics;

#[test]
fn only_the_victims_limit_counts_and_full_health_only_allows_a_cure() {
    let mut patient = Patient {
        key: (7, 9),
        hp: Some(60),
        below: 70,
        distance: 5.,
    };
    assert_eq!(patient.need(false), Some((85, Care::Heal)));
    patient.below = 60;
    assert_eq!(patient.need(false), None);
    patient.hp = Some(100);
    assert_eq!(patient.need(false), None);
    assert_eq!(patient.need(true), Some((100, Care::Cure)));
    patient.hp = Some(0);
    assert_eq!(patient.need(true), None);
    patient.hp = None;
    assert_eq!(patient.need(false), None);
}

#[test]
fn the_healer_never_casts_an_offensive_blind_or_a_damage_spell() {
    let mut data = Definition {
        beneficial: Some(true),
        target_type: Some(5),
        mechanics: Mechanics::from_fields(&["0"; 183]),
        ..Definition::default()
    };
    data.mechanics.as_mut().unwrap().effects[0].base = 10;
    assert!(suitable(&data, Care::Heal));
    data.mechanics.as_mut().unwrap().effects[0].base = -10;
    assert!(!suitable(&data, Care::Heal));
    data.mechanics.as_mut().unwrap().effects[0].id = BLIND;
    data.beneficial = Some(false);
    assert!(!suitable(&data, Care::Cure));
    data.beneficial = Some(true);
    assert!(suitable(&data, Care::Cure));
}

#[test]
fn only_a_lasting_single_target_health_increase_counts_as_a_buff() {
    let mut data = Definition {
        beneficial: Some(true),
        target_type: Some(5),
        mechanics: Mechanics::from_fields(&["0"; 183]),
        ..Definition::default()
    };
    let effect = &mut data.mechanics.as_mut().unwrap().effects[0];
    effect.id = 69;
    effect.base = 20;
    assert!(!suitable(&data, Care::Buff));
    data.mechanics.as_mut().unwrap().duration_formula = 3;
    assert!(suitable(&data, Care::Buff));
    data.target_type = Some(41);
    assert!(!suitable(&data, Care::Buff));
}

#[test]
fn a_blocked_member_does_not_hold_up_the_whole_group() {
    let mut healer = Healer::default();
    let now = Instant::now();
    healer.completed(4, ResultOfCast::NoLineOfSight, now);
    assert_eq!(healer.retry[&4], now + Duration::from_secs(5));
    assert!(!healer.retry.contains_key(&5));
    assert!(healer.next.unwrap() < healer.retry[&4]);
    healer.reset();
    assert!(healer.retry.is_empty());
}

#[test]
fn a_player_outside_the_plan_is_healed_below_half_health() {
    let host = crate::host::tests::healer_with_guest();
    let healer = Healer {
        limits: vec![35],
        ..Healer::default()
    };
    let mut guest = host
        .patients(&healer)
        .into_iter()
        .find(|p| p.key.0 == 42)
        .unwrap();
    assert_eq!(guest.need(false), Some((98, Care::Heal)));
    guest.hp = Some(50);
    assert_eq!(guest.need(false), None);
}

#[test]
fn a_player_who_tanks_is_healed_at_the_tanks_limit() {
    let host = crate::host::tests::healer_with_guest();
    let guest = host
        .world
        .spawn(42)
        .map(|spawn| spawn.state.name.to_ascii_uppercase());
    let healer = Healer {
        limits: vec![35],
        tank_player: guest,
        ..Healer::default()
    };
    let below = |id| {
        host.patients(&healer)
            .into_iter()
            .find(|p| p.key.0 == id)
            .map(|p| p.below)
    };
    assert_eq!(below(42), Some(TANK_LIMIT));
}

#[test]
fn a_badly_hurt_tank_goes_before_a_member_who_is_a_little_lower() {
    let need = |hp, below| {
        Patient {
            key: (7, 9),
            hp: Some(hp),
            below,
            distance: 5.,
        }
        .need(false)
        .unwrap()
        .0
    };
    assert!(need(45, 70) < need(44, 50));
    assert!(need(30, 50) < need(45, 70));
    assert!(need(20, 50) < need(20, 45));
    assert!(need(99, 100) < 100);
}

#[test]
fn a_mana_refusal_releases_the_standing_hold_and_only_blocks_one_spell() {
    let mut healer = Healer::default();
    let now = Instant::now();
    healer.completed(4, ResultOfCast::NoMana, now);
    healer.insufficient_mana(73, 27, now);
    assert!(!healer.busy(false, Some(Phase::Hold), now));
    assert_eq!(healer.short.get(&73), Some(&(27, now)));
    assert!(!healer.short.contains_key(&75));
    healer.reset();
    assert!(healer.short.is_empty());
}

#[test]
fn the_healer_stays_up_between_casts_but_a_retreat_breaks_one_off() {
    let mut healer = Healer::default();
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    let hold = Some(Phase::Hold);
    assert!(!healer.busy(false, hold, now));
    healer.completed(4, ResultOfCast::Landed, now);
    // The same member can be healed again after one second.
    assert_eq!(healer.retry[&4], at(1000));
    assert!(healer.busy(false, hold, at(1000)));
    assert!(!healer.busy(false, hold, at(1500)));
    assert!(healer.busy(true, hold, at(5000)));
    assert!(!healer.busy(true, Some(Phase::Escape([0.; 3])), now));
}
