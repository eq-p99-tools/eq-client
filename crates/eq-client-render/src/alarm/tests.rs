use super::*;
use crate::{clicks::testing as clicks, online::testing, real_clock::TestNow};

#[test]
fn the_boxes_read_as_the_programs_whole_numbers_and_minutes_carry() {
    assert_eq!(whole("0"), 0);
    assert_eq!(whole(" 12abc"), 12);
    assert_eq!(whole("+5"), 5);
    assert_eq!(whole("-3"), 0);
    assert_eq!(whole(""), 0);
    assert_eq!(whole("x1"), 0);
    assert_eq!(normalized(1, 135), (3, 15));
    assert_eq!(normalized(0, 59), (0, 59));
    assert_eq!(Control::of("ALRW_OkButton"), Some(Control::SetTime));
    assert_eq!(Control::of("ALRW_CancelButton"), Some(Control::Skip));
    assert_eq!(
        Control::of("ALRW_NeverShowAgainCheckbox"),
        Some(Control::NeverAgain)
    );
    assert_eq!(
        Field::of(WindowId::Alarm, Some("ALRW_MinutesEditbox")),
        Some(Field::Minutes)
    );
    assert_eq!(Field::of(WindowId::Map, Some("ALRW_MinutesEditbox")), None);
}

/// An app with the alarm's systems, a run that started at `start`, and the
/// player out of the world.
fn app(start: Instant) -> App {
    let mut app = App::new();
    clicks::install(&mut app);
    app.insert_resource(Alarm::launched_at(start))
        .insert_resource(TestNow(start))
        .insert_resource(OnlineState::new(true))
        .init_resource::<OptionsState>()
        .init_resource::<Shown>()
        .init_resource::<Stack>()
        .init_resource::<crate::confirm::Asked>()
        .add_systems(Update, (offer, buttons, ring).chain());
    app
}

fn enter(app: &mut App) {
    let mut online = OnlineState::new(true);
    testing::admit(&mut online, 1, testing::player(7));
    app.insert_resource(online);
    app.update();
}

fn open(app: &App) -> bool {
    app.world().resource::<Shown>().is_open(WINDOW)
}

#[test]
fn set_time_arms_the_alarm_which_chimes_once_with_an_ok_notice() {
    let start = Instant::now();
    let mut app = app(start);
    app.update();
    assert!(!open(&app));
    enter(&mut app);
    assert!(open(&app));
    let set = app
        .world_mut()
        .spawn((Control::SetTime, Interaction::None))
        .id();
    {
        let mut alarm = app.world_mut().resource_mut::<Alarm>();
        alarm.hours = "1".into();
        alarm.minutes = "75".into();
    }
    clicks::click(&mut app, set);
    assert!(!open(&app));
    let alarm = app.world().resource::<Alarm>();
    // 75 minutes carry: 2 hours and 15 minutes from now.
    let after = Duration::from_mins(2 * 60 + 15);
    assert_eq!(alarm.left(start), Some(after));
    assert_eq!(alarm.session(start + after), after);
    assert!(
        app.world()
            .resource::<OptionsState>()
            .on(Toggle::ShowAlarmWindow)
    );

    // A second before, nothing; at the time, the notice, once.
    app.insert_resource(TestNow(
        (start + after).checked_sub(Duration::from_secs(1)).unwrap(),
    ));
    app.update();
    assert_eq!(
        app.world().resource::<crate::confirm::Asked>().notice(),
        None
    );
    app.insert_resource(TestNow(start + after));
    app.update();
    app.update();
    let asked = app.world().resource::<crate::confirm::Asked>();
    assert_eq!(
        asked.notice(),
        Some("Your session (2 hours and 15 minutes) has ended.")
    );
    assert_eq!(app.world().resource::<Alarm>().left(start), None);
}

#[test]
fn the_window_shows_once_a_run_and_skip_with_the_box_turns_it_off() {
    let start = Instant::now();
    let mut app = app(start);
    enter(&mut app);
    assert!(open(&app));
    let never = app
        .world_mut()
        .spawn((Control::NeverAgain, Interaction::None))
        .id();
    let skip = app
        .world_mut()
        .spawn((Control::Skip, Interaction::None))
        .id();
    clicks::click(&mut app, never);
    assert_eq!(
        app.world().resource::<Alarm>().checked(Control::NeverAgain),
        Some(true)
    );
    clicks::click(&mut app, skip);
    assert!(!open(&app));
    assert_eq!(app.world().resource::<Alarm>().left(start), None);
    assert!(
        !app.world()
            .resource::<OptionsState>()
            .on(Toggle::ShowAlarmWindow)
    );
    // Leaving and entering again in the same run offers nothing.
    app.insert_resource(OnlineState::new(true));
    app.update();
    app.world_mut()
        .resource_mut::<OptionsState>()
        .options
        .set(Toggle::ShowAlarmWindow, true);
    enter(&mut app);
    assert!(!open(&app));
}

#[test]
fn a_character_with_the_option_off_is_not_offered_the_window() {
    let start = Instant::now();
    let mut app = app(start);
    let mut options = eq_client_core::options::Options::default();
    options.set(Toggle::ShowAlarmWindow, false);
    app.insert_resource(OptionsState::new(&options));
    enter(&mut app);
    assert!(!open(&app));
    // Nor later in the run.
    app.update();
    assert!(!open(&app));
}
