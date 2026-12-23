use super::*;

/// The windows the form is laid out for.
const WINDOWS: [(f32, f32); 7] = [
    (800.0, 600.0),
    (1024.0, 768.0),
    (1280.0, 720.0),
    (1366.0, 768.0),
    (1920.0, 1080.0),
    (2560.0, 1440.0),
    (3440.0, 1440.0),
];

/// Where the stock skin's trademark lines lie, about.
const WORDS: Area = Area {
    x: 25.0,
    y: 398.0,
    width: 250.0,
    height: 66.0,
};

const IDLE: &str = "Navmeshes: 38 / 211 zones";
const BUILDING: &str = "Navmeshes: 38 / 211 zones (building ecommons and 2 more), 2 failed";

fn apart(one: &Area, other: &Area) -> bool {
    one.x + one.width <= other.x
        || other.x + other.width <= one.x
        || one.y + one.height <= other.y
        || other.y + other.height <= one.y
}

fn form_of(beside: &Beside) -> Area {
    Area {
        x: beside.origin.x + FORM.x,
        y: beside.origin.y + FORM.y,
        ..FORM
    }
}

#[test]
fn everything_stands_whole_and_apart_in_every_window() {
    for window in WINDOWS {
        for line in [None, Some(IDLE), Some(BUILDING)] {
            let beside = Beside::in_window(window, line, Some(WORDS)).unwrap();
            let boxes: Vec<_> = [form_of(&beside), beside.picker]
                .into_iter()
                .chain(beside.prebuild)
                .chain(beside.words.map(|(area, _)| area))
                .collect();
            assert_eq!(boxes.len(), if line.is_some() { 4 } else { 3 });
            for (index, one) in boxes.iter().enumerate() {
                assert!(
                    one.x >= 16.0
                        && one.y >= 16.0
                        && one.x + one.width <= window.0 - 16.0
                        && one.y + one.height <= window.1 - 16.0,
                    "{window:?} {line:?} {one:?}"
                );
                // On whole pixels, so the skin's art stays sharp.
                assert_eq!((one.x.fract(), one.y.fract()), (0.0, 0.0), "{window:?}");
                for other in &boxes[index + 1..] {
                    assert!(apart(one, other), "{window:?} {line:?} {one:?} {other:?}");
                }
            }
        }
    }
}

#[test]
fn the_plates_line_up_with_the_form_at_even_gaps() {
    for window in [(1280.0, 720.0), (1920.0, 1080.0)] {
        for line in [IDLE, BUILDING] {
            let beside = Beside::in_window(window, Some(line), None).unwrap();
            let (form, under) = (form_of(&beside), beside.prebuild.unwrap());
            let middle = |area: &Area| area.x + area.width / 2.0;
            for plate in [&beside.picker, &under] {
                assert!((middle(plate) - middle(&form)).abs() <= 1.0, "{window:?}");
            }
            let over = form.y - (beside.picker.y + beside.picker.height);
            assert_eq!((over, under.y - (form.y + form.height)), (GAP, GAP));
            // As much above it all as under it, to a pixel.
            let below = window.1 - (under.y + under.height);
            assert!((beside.picker.y - below).abs() <= 1.0, "{window:?}");
        }
    }
    let beside = Beside::in_window((1920.0, 1080.0), None, None).unwrap();
    let form = form_of(&beside);
    assert_eq!(1920.0 - (form.x + form.width), 96.0);
}

#[test]
fn a_window_too_small_for_both_keeps_the_screen_as_it_is() {
    for window in [(799.0, 1000.0), (1000.0, 599.0), (640.0, 480.0)] {
        assert_eq!(Beside::in_window(window, None, None), None);
    }
}
