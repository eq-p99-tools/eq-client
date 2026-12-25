use super::*;

const FRAME: f32 = 1.0 / 60.0;

/// Steps the card through `seconds` of `seen` at 60 frames a second.
fn run(card: &mut TitleCard, seen: Seen, seconds: f32) {
    let mut left = seconds;
    while left > FRAME / 2.0 {
        card.step(seen, FRAME);
        left -= FRAME;
    }
}

#[test]
fn the_card_covers_from_the_first_frame_and_fades_as_the_scene_takes_its_place() {
    let mut card = TitleCard::default();
    assert!(card.drawn());
    card.step(Seen::Coming, FRAME);
    assert_eq!((card.alpha, card.place), (1.0, Place::Over));
    assert_eq!(card.layer(), Layer::Tool.base() - 1);
    run(&mut card, Seen::Coming, 1.2);
    assert_eq!((card.alpha, card.place), (1.0, Place::Over));
    // Half way through the fade it is half drawn, over the scene.
    run(&mut card, Seen::Scene, FADE / 2.0);
    assert!((card.alpha - 0.5).abs() < 0.05, "{}", card.alpha);
    assert!(card.drawn());
    run(&mut card, Seen::Scene, FADE);
    assert_eq!(card.alpha, 0.0);
    assert!(!card.drawn());
}

#[test]
fn a_long_first_frame_does_not_skip_the_fade() {
    let mut card = TitleCard::default();
    card.step(Seen::Coming, FRAME);
    card.step(Seen::Scene, 3.0);
    assert!(card.alpha > 0.9, "{}", card.alpha);
}

#[test]
fn where_the_scene_wont_come_the_card_stays_behind_the_login_form() {
    // Turned off: the scene is settled at once, never shown.
    let mut card = TitleCard::default();
    card.step(Seen::Without, FRAME);
    assert_eq!((card.alpha, card.place), (1.0, Place::Behind));
    assert!(card.drawn());
    assert_eq!(card.layer(), Layer::Screen.base() - 2);
    // Given up while read: it was covering, and stays, now behind.
    let mut card = TitleCard::default();
    run(&mut card, Seen::Coming, 1.0);
    card.step(Seen::Without, FRAME);
    assert_eq!((card.alpha, card.place), (1.0, Place::Behind));
    // Given up after it was shown (a slow computer): it fades back in.
    let mut card = TitleCard::default();
    run(&mut card, Seen::Coming, 1.0);
    run(&mut card, Seen::Scene, 2.0);
    assert!(!card.drawn());
    card.step(Seen::Without, FRAME);
    assert!(card.drawn() && card.alpha < 0.1, "{}", card.alpha);
    run(&mut card, Seen::Without, FADE);
    assert_eq!((card.alpha, card.place), (1.0, Place::Behind));
}

#[test]
fn a_slow_read_goes_on_behind_the_login_form() {
    let mut card = TitleCard::default();
    run(&mut card, Seen::Coming, COVER_LIMIT - 0.5);
    assert_eq!(card.place, Place::Over);
    run(&mut card, Seen::Coming, 1.0);
    assert_eq!((card.alpha, card.place), (1.0, Place::Behind));
    // The scene that comes later still takes the card's place.
    run(&mut card, Seen::Scene, FADE + 0.1);
    assert!(!card.drawn());
}

#[test]
fn off_the_login_screens_or_in_a_picture_run_there_is_no_card() {
    let mut card = TitleCard::default();
    card.step(Seen::Away, FRAME);
    assert!(!card.drawn());
    // Back on the login screens, it covers them at once.
    card.step(Seen::Coming, FRAME);
    assert_eq!((card.alpha, card.place), (1.0, Place::Over));
    // And its time covering starts again.
    run(&mut card, Seen::Coming, COVER_LIMIT - 1.0);
    card.step(Seen::Away, FRAME);
    run(&mut card, Seen::Coming, COVER_LIMIT - 1.0);
    assert_eq!(card.place, Place::Over);
}

#[test]
fn between_two_scenes_the_card_fades_back_in() {
    let mut card = TitleCard::default();
    run(&mut card, Seen::Coming, 1.0);
    run(&mut card, Seen::Scene, 2.0);
    card.step(Seen::Coming, FRAME);
    assert!(card.drawn() && card.alpha < 0.1, "{}", card.alpha);
    run(&mut card, Seen::Coming, FADE);
    assert_eq!(card.alpha, 1.0);
}

#[test]
fn the_login_screens_stand_beside_the_card_as_beside_the_scene() {
    let mut card = TitleCard::default();
    assert!(crate::login::over(None, Some(&card)));
    card.step(Seen::Away, FRAME);
    assert!(!crate::login::over(None, Some(&card)));
    assert!(!crate::login::over(None, None));
}

#[test]
fn the_card_is_drawn_on_the_first_frame_and_hidden_in_a_picture_run() {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins)
        .init_resource::<LoginScene>()
        .init_resource::<TitleCard>()
        .add_systems(Startup, spawn)
        .add_systems(Update, show);
    app.update();
    let mut roots = app
        .world_mut()
        .query_filtered::<(&Visibility, &GlobalZIndex), With<CardRoot>>();
    // The scene isn't wanted here, as in a picture run: no card.
    let (visibility, _) = roots.single(app.world()).unwrap();
    assert_eq!(*visibility, Visibility::Hidden);
    let words = app
        .world_mut()
        .query::<&Text>()
        .iter(app.world())
        .map(|text| text.0.clone())
        .collect::<Vec<_>>();
    assert_eq!(words, [TITLE]);
}
