//! The title card: this client's own name on a dark field, from the first
//! frame. While the login screens' live scene is read it covers them, and it
//! fades as the scene takes its place. Where the scene will not come (the
//! player turned it off, its files are missing, or this computer can't keep
//! up) the card stays behind the login form instead of the skin's still
//! picture. Adam's choice (12-25): the skin's picture on black is gone from
//! the login screen.
//!
//! A run that takes a picture or runs a script without asking for the scene
//! keeps the still picture, which is the same each time: the scene isn't
//! wanted there, and neither is the card.
use crate::{login_scene::LoginScene, theme, windows::Layer};
use bevy::prelude::*;

#[cfg(test)]
#[path = "title_card_tests.rs"]
mod tests;

/// The words on the card.
pub(crate) const TITLE: &str = "Marginal Advantage";

/// Seconds the card takes to fade either way.
const FADE: f32 = 0.6;

/// The most seconds the card covers the login screens while the scene is
/// read. A slow read then goes on behind the login form, which can be used.
const COVER_LIMIT: f32 = 6.0;

/// The longest frame a fade counts, so the first frames' long waits for
/// graphics programs can't skip it.
const LONGEST_FRAME: f32 = 1.0 / 20.0;

/// The card's field, top to foot.
const TOP: Color = Color::srgb(0.055, 0.075, 0.105);
const FOOT: Color = Color::srgb(0.010, 0.012, 0.020);

/// The title's and the rule's colours.
const TITLE_INK: Color = theme::INK_WARM;
const RULE_INK: Color = Color::srgb(0.58, 0.50, 0.32);

/// What stands behind the login screens, as the card sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Seen {
    /// No login screen wants the scene: off them, or a picture or script run.
    #[default]
    Away,
    /// The scene is being read.
    Coming,
    /// The scene is in place.
    Scene,
    /// The scene won't come for the rest of these login screens.
    Without,
}

impl Seen {
    pub(crate) const fn of(scene: &LoginScene) -> Self {
        if !scene.wanted() {
            Self::Away
        } else if scene.shown() {
            Self::Scene
        } else if scene.settled() {
            Self::Without
        } else {
            Self::Coming
        }
    }
}

/// Where the card stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Over the login screens, hiding them.
    Over,
    /// Behind the login form.
    Behind,
    /// Not drawn.
    Gone,
}

/// The card's state.
#[derive(Resource, Debug)]
pub(crate) struct TitleCard {
    alpha: f32,
    place: Place,
    /// Seconds it has covered the login screens since they came up.
    covered: f32,
    last: Seen,
}

impl Default for TitleCard {
    fn default() -> Self {
        Self {
            alpha: 1.0,
            place: Place::Over,
            covered: 0.0,
            last: Seen::Away,
        }
    }
}

impl TitleCard {
    /// A card that is not drawn, as in a run that takes pictures.
    #[cfg(test)]
    pub(crate) const fn gone() -> Self {
        Self {
            alpha: 0.0,
            place: Place::Gone,
            covered: 0.0,
            last: Seen::Away,
        }
    }

    /// Whether the card is drawn, over the login screens or behind them; the
    /// login form then stands at the window's right, as over the scene.
    pub(crate) fn drawn(&self) -> bool {
        self.place != Place::Gone && self.alpha > 0.0
    }

    /// Moves the card on by `seconds` towards what `seen` asks for.
    fn step(&mut self, seen: Seen, seconds: f32) {
        let fade = seconds.clamp(0.0, LONGEST_FRAME) / FADE;
        match seen {
            Seen::Away => {
                self.alpha = 0.0;
                self.place = Place::Gone;
                self.covered = 0.0;
            }
            Seen::Coming => {
                // Fresh on the login screens it covers at once, so nothing of
                // them shows; between two scenes it fades back in.
                self.alpha = if self.last == Seen::Away {
                    1.0
                } else {
                    (self.alpha + fade).min(1.0)
                };
                self.covered += seconds.max(0.0);
                self.place = if self.covered < COVER_LIMIT && self.place != Place::Behind {
                    Place::Over
                } else {
                    Place::Behind
                };
            }
            Seen::Scene => {
                self.alpha = (self.alpha - fade).max(0.0);
                self.covered = 0.0;
                if self.alpha == 0.0 {
                    self.place = Place::Gone;
                }
            }
            Seen::Without => {
                self.alpha = if self.last == Seen::Away {
                    1.0
                } else {
                    (self.alpha + fade).min(1.0)
                };
                self.place = Place::Behind;
            }
        }
        self.last = seen;
    }

    fn layer(&self) -> i32 {
        match self.place {
            // Under the tools a player raises before play, such as Options.
            Place::Over | Place::Gone => Layer::Tool.base() - 1,
            // Under the login screens' own covers.
            Place::Behind => Layer::Screen.base() - 2,
        }
    }
}

/// The card's root.
#[derive(Component)]
pub(crate) struct CardRoot;

/// A part of the card drawn in this colour at full strength.
#[derive(Component)]
pub(crate) struct Ink(Color);

fn field(alpha: f32) -> BackgroundGradient {
    BackgroundGradient::from(LinearGradient::to_bottom(vec![
        ColorStop::auto(TOP.with_alpha(alpha)),
        ColorStop::auto(FOOT.with_alpha(alpha)),
    ]))
}

/// Puts the card up with the first frame.
pub(crate) fn spawn(mut commands: Commands) {
    commands
        .spawn((
            CardRoot,
            Name::new("Title card"),
            GlobalZIndex(Layer::Tool.base() - 1),
            Node {
                position_type: PositionType::Absolute,
                width: percent(100),
                height: percent(100),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                row_gap: px(14),
                ..default()
            },
            field(1.0),
        ))
        .with_children(|card| {
            card.spawn((
                Text::new(TITLE),
                TextFont {
                    font_size: FontSize::Px(46.0),
                    ..theme::bold_font(theme::Size::Display)
                },
                TextColor(TITLE_INK),
                Ink(TITLE_INK),
            ));
            card.spawn((
                Node {
                    width: px(260),
                    height: px(2),
                    ..default()
                },
                BackgroundColor(RULE_INK),
                Ink(RULE_INK),
            ));
        });
}

/// Fades, raises or lowers the card as the login scene comes and goes.
pub(crate) fn show(
    time: Res<Time<Real>>,
    scene: Res<LoginScene>,
    mut card: ResMut<TitleCard>,
    mut roots: Query<
        (
            &mut Visibility,
            &mut GlobalZIndex,
            &mut BackgroundGradient,
            &Children,
        ),
        With<CardRoot>,
    >,
    mut inks: Query<(&Ink, Option<&mut TextColor>, Option<&mut BackgroundColor>)>,
) {
    let was = (card.alpha, card.place);
    card.step(Seen::of(&scene), time.delta_secs());
    if (card.alpha, card.place) == was {
        return;
    }
    let alpha = card.alpha;
    for (mut visibility, mut layer, mut gradient, children) in &mut roots {
        visibility.set_if_neq(if card.drawn() {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
        layer.set_if_neq(GlobalZIndex(card.layer()));
        *gradient = field(alpha);
        for &child in children {
            let Ok((ink, text, back)) = inks.get_mut(child) else {
                continue;
            };
            let color = ink.0.with_alpha(alpha);
            if let Some(mut text) = text {
                text.set_if_neq(TextColor(color));
            }
            if let Some(mut back) = back {
                back.set_if_neq(BackgroundColor(color));
            }
        }
    }
}
