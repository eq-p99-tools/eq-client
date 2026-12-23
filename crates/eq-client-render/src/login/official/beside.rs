//! The login form over the live scene: the form cut out of the skin's
//! picture ([`super::panel`]) at the window's right, the login server picker
//! on a plate over it and the navmesh batch's button on one under it, and
//! what else the skin's screen says, its trademark lines, at the window's
//! bottom left. Ours, laid out for Adam's choice of the form at the right
//! with the scene across the window (12-22).
use super::panel::{AXIS, BOTTOM, LEFT, RIGHT, TOP};
use super::{
    Area, Context, Element, Justify, LOGIN_STATUS, LoginRoot, PICKER, PREBUILD, Screen, at, form,
    picker, pieces, place, prebuild_control, size, status, still, whole_picture,
};
use crate::navmesh_prebuild::NavmeshPrebuild;
use bevy::prelude::*;

/// The smallest window the form stands beside the scene in; a smaller one
/// shows the login screen as it is without the scene.
const SMALLEST: (f32, f32) = (800.0, 600.0);

/// How far the form keeps from the window's right, as a share of the
/// window's width, and at the least.
const MARGIN: (f32, f32) = (0.05, 16.0);

/// How far the skin's other words keep from the window's bottom left.
const CORNER: f32 = 16.0;

/// The gap between the form and the plates over and under it.
const GAP: f32 = 6.0;

/// The room inside a plate's edges, and the round of its corners.
const PADDING: f32 = 8.0;
const ROUND: f32 = 10.0;

/// The login server picker's plate: its width, and its height, for the
/// picker's name, its button and the room round them.
const PICKER_PLATE: (f32, f32) = (PICKER.width + 28.0, 66.0);

/// The navmesh batch's plate, wide enough for its line when idle, and as
/// wide as the form for the longer one while it builds.
const PREBUILD_PLATE: (f32, f32) = (PICKER_PLATE.0, 62.0);

/// The longest line the narrower navmesh plate has room for, in letters.
const SHORT_LINE: usize = 36;

/// What a plate is filled with, so that words on it read over any scene.
const PLATE: Color = Color::srgba(0.02, 0.02, 0.03, 0.86);

/// The same, fainter, for the skin's other words.
const FAINT: Color = Color::srgba(0.02, 0.02, 0.03, 0.55);

/// Where everything stands, from the window's top left, in whole units: one
/// is a pixel of the screen here ([`crate::device_pixels`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Beside {
    /// The top left corner the login screen's own places count from.
    pub(super) origin: Vec2,
    /// The login server picker's plate.
    pub(super) picker: Area,
    /// The navmesh batch's plate, where it is offered.
    pub(super) prebuild: Option<Area>,
    /// The plate for the screen's other words, and where they lie in the
    /// skin's screen.
    pub(super) words: Option<(Area, Area)>,
}

#[allow(clippy::cast_precision_loss, reason = "places on a small picture")]
const fn units(pixels: u32) -> f32 {
    pixels as f32
}

/// The form's place on the login screen.
const FORM: Area = Area {
    x: units(LEFT),
    y: units(TOP),
    width: units(RIGHT - LEFT),
    height: units(BOTTOM - TOP),
};

impl Beside {
    /// Where everything stands in a window of this size, as the UI lays out,
    /// with the navmesh batch's line if it is offered, and where the skin's
    /// other words lie; None in a window too small.
    pub(super) fn in_window(
        (width, height): (f32, f32),
        prebuild: Option<&str>,
        words: Option<Area>,
    ) -> Option<Self> {
        if width < SMALLEST.0 || height < SMALLEST.1 {
            return None;
        }
        let margin = (width * MARGIN.0).max(MARGIN.1);
        let left = (width - margin - FORM.width).floor();
        // A plate as wide as this, even about the form's axis.
        let middle = left + units(AXIS) + 0.5 - FORM.x;
        let plate = |width: f32, height: f32, y: f32| Area {
            x: (middle - width / 2.0).floor(),
            y,
            width,
            height,
        };
        let over = PICKER_PLATE.1 + GAP;
        let under = prebuild.map(|line| {
            let width = if line.chars().count() > SHORT_LINE {
                FORM.width
            } else {
                PREBUILD_PLATE.0
            };
            (width, PREBUILD_PLATE.1)
        });
        // What stands under the form counts to the middle only with room.
        let whole = over + FORM.height + GAP + PREBUILD_PLATE.1;
        let room = whole + 2.0 * MARGIN.1 <= height;
        let tall = if under.is_some() && room {
            whole
        } else {
            over + FORM.height
        };
        let top = ((height - tall) / 2.0).floor();
        let words = words.map(|inside| {
            let (wide, high) = (inside.width + 2.0 * PADDING, inside.height + 2.0 * PADDING);
            let area = Area {
                x: CORNER,
                y: (height - CORNER - high).floor(),
                width: wide.ceil(),
                height: high.ceil(),
            };
            (area, inside)
        });
        let prebuild = under.map(|(width, high)| {
            if room {
                plate(width, high, top + over + FORM.height + GAP)
            } else {
                // Over the words at the left.
                let floor = words.map_or(height - CORNER, |(area, _)| area.y - GAP);
                Area {
                    x: CORNER,
                    y: floor - high,
                    width: width.min(left - 2.0 * CORNER),
                    height: high,
                }
            }
        });
        Some(Self {
            origin: Vec2::new(left - FORM.x, top + over - FORM.y),
            picker: plate(PICKER_PLATE.0, PICKER_PLATE.1, top),
            prebuild,
            words,
        })
    }
}

/// Whether an element of the login screen lies left of the form, on the part
/// of the skin's picture the scene takes the place of.
fn outside_form(element: &Element, screen: &Area) -> Option<Area> {
    let (area, anchors) = match element {
        Element::Label(label) if !label.text.trim().is_empty() => (label.area, label.anchors),
        Element::Button(button) => (button.area, button.anchors),
        Element::TextBox(text) => (text.area, text.anchors),
        Element::View(view) => (view.area, view.anchors),
        _ => return None,
    };
    let area = place(area, anchors, screen);
    (area.x + area.width / 2.0 < FORM.x).then_some(area)
}

/// The login screen's own box.
fn whole(screen: &Screen) -> Area {
    let (width, height) = size(screen);
    Area {
        x: 0.0,
        y: 0.0,
        width,
        height,
    }
}

/// The box round what the login screen says beside its form, if anything.
pub(super) fn left_over(screen: &Screen) -> Option<Area> {
    let inside = whole(screen);
    screen
        .pieces
        .iter()
        .filter_map(|(_, element)| outside_form(element, &inside))
        .reduce(|all, area| {
            let (x, y) = (all.x.min(area.x), all.y.min(area.y));
            Area {
                x,
                y,
                width: (all.x + all.width).max(area.x + area.width) - x,
                height: (all.y + all.height).max(area.y + area.height) - y,
            }
        })
}

/// A dark plate with round corners, edged in this colour.
fn plate(parent: &mut ChildSpawnerCommands, area: Area, fill: Color, edge: Option<Color>) {
    let mut drawn = parent.spawn((
        Node {
            border: UiRect::all(px(if edge.is_some() { 2.0 } else { 0.0 })),
            border_radius: BorderRadius::all(px(ROUND)),
            ..at(area.x, area.y, area.width, area.height)
        },
        BackgroundColor(fill),
    ));
    if let Some(edge) = edge {
        drawn.insert(BorderColor::all(edge));
    }
}

/// Draws the login screen over the live scene.
pub(super) fn draw(
    commands: &mut Commands,
    art: &mut crate::sheets::Art,
    (screen, image, edge): (&Screen, Handle<Image>, Color),
    stands: &Beside,
    (context, prebuild): (Context, Option<&NavmeshPrebuild>),
) {
    let inside = whole(screen);
    let front = context.front;
    super::super::cover(commands, LoginRoot)
        .insert(BackgroundColor(Color::NONE))
        .with_children(|window| {
            if let Some((area, words)) = stands.words {
                plate(window, area, FAINT, None);
                // The skin's own places, moved to the plate.
                let moved = Area {
                    x: area.x + PADDING - words.x,
                    y: area.y + PADDING - words.y,
                    ..inside
                };
                let said = (screen.pieces.iter())
                    .filter(|(_, element)| outside_form(element, &inside).is_some());
                pieces(window, art, said, &moved, context);
            }
            if front.chosen().is_some() {
                plate(window, stands.picker, PLATE, Some(edge));
                let button = Area {
                    x: stands.picker.x + (stands.picker.width - PICKER.width) / 2.0,
                    y: stands.picker.y + stands.picker.height - PICKER.height - PADDING,
                    ..PICKER
                };
                picker(window, art, (screen, button), front);
            }
            if let Some((area, prebuild)) = stands.prebuild.zip(prebuild) {
                plate(window, area, PLATE, Some(edge));
                let button = Area {
                    x: area.x + ((area.width - PREBUILD.width) / 2.0).floor(),
                    y: area.y + PADDING + 1.0,
                    ..PREBUILD
                };
                let line = Area {
                    x: area.x + PADDING,
                    y: button.y + button.height + 4.0,
                    width: area.width - 2.0 * PADDING,
                    height: 16.0,
                };
                prebuild_control(
                    window,
                    art,
                    screen,
                    (button, line, Justify::Center),
                    prebuild,
                );
            }
            window
                .spawn(at(
                    stands.origin.x,
                    stands.origin.y,
                    inside.width,
                    inside.height,
                ))
                .with_children(|stage| {
                    let picture = Area {
                        x: FORM.x,
                        width: FORM.width,
                        ..inside
                    };
                    whole_picture(stage, image, picture);
                    let controls = screen.pieces.iter().filter(|(_, element)| {
                        !still(element) && outside_form(element, &inside).is_none()
                    });
                    pieces(stage, art, controls, &inside, context);
                    status(stage, LOGIN_STATUS, form::guidance(front), Justify::Center);
                });
        });
}

#[cfg(test)]
mod tests;
