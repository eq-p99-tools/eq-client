//! Our login cover. Each layer fades on its own. Both let input through.
use super::{LoginScene, SIZE};
use bevy::prelude::*;

/// The logo's design box without its shadow, the most it takes of the
/// height and the colour at the edge of the background.
const DESIGN: (f32, f32, f32) = (1240.0, 760.0, 0.54);
pub(crate) const CLEAR: Color = Color::srgb_u8(6, 20, 28);
const MARGIN: f32 = 40.0;
const LOGO_SECONDS: f32 = 0.25;

/// The client's own pictures, kept across skin changes.
pub(super) struct Pictures {
    background: Handle<Image>,
    logo: Handle<Image>,
    aspect: f32,
}

impl Pictures {
    pub(super) fn read(images: &mut Assets<Image>) -> Self {
        let read = |bytes: &[u8]| {
            let pixels = image::load_from_memory(bytes)
                .expect("bundled login picture")
                .into_rgba8();
            let mut image = crate::sheets::image(pixels);
            image.sampler = bevy::image::ImageSampler::linear();
            image
        };
        let background = read(include_bytes!("loading/background.jpg"));
        let size = background.size_f32();
        Self {
            background: images.add(background),
            logo: images.add(read(include_bytes!("loading/logo.png"))),
            aspect: size.x / size.y,
        }
    }
}

/// The logo sits in the middle while loading. As a permanent background,
/// it leaves the right half of the installed picture for the controls.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Place {
    Centre,
    Beside,
}

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    place: Place,
    window: (f32, f32),
}

impl Layout {
    /// Fit the background to the height and crop from each side equally.
    /// The shadow reaches past the logo's design box on all four sides.
    fn nodes(self, aspect: f32) -> [Node; 2] {
        let (width, height) = self.window;
        let room = match self.place {
            Place::Centre => width,
            Place::Beside => width * 0.5,
        };
        let (wide, tall, limit) = DESIGN;
        let scale = (0.9 * room / wide).min(limit * height / tall);
        let background = height * aspect;
        let logo = (wide + 2.0 * MARGIN) * scale;
        let high = (tall + 2.0 * MARGIN) * scale;
        [
            super::at((width - background) * 0.5, 0.0, background, height),
            super::at((room - logo) * 0.5, (height - high) * 0.5, logo, high),
        ]
    }

    /// Past 32:9 the picture leaves these margins uncovered. Give just
    /// those pixels the edge colour, so the fade never shades the scene twice.
    fn margins(self, aspect: f32) -> [Node; 2] {
        let (width, height) = self.window;
        let gap = ((width - height * aspect) * 0.5).max(0.0);
        [0.0, width - gap].map(|x| super::at(x, 0.0, gap, height))
    }

    fn layer(self) -> GlobalZIndex {
        let screen = crate::windows::Layer::Screen.base();
        GlobalZIndex(match self.place {
            Place::Centre => screen,
            Place::Beside => screen - 2,
        })
    }
}

/// The cover lasts across form redraws and leaves as soon as login ends.
pub(crate) struct Drawn {
    root: Entity,
    layers: [Entity; 2],
    margins: [Entity; 2],
    layout: Layout,
    elapsed: f32,
}

impl Drawn {
    pub(super) fn present(
        previous: &mut Option<Self>,
        commands: &mut Commands,
        pictures: Option<&Pictures>,
        place: Option<Place>,
        window: Option<(f32, f32)>,
        scene: &LoginScene,
    ) {
        let (Some(pictures), Some(place)) = (pictures, place) else {
            if let Some(old) = previous.take() {
                commands.entity(old.root).despawn();
            }
            return;
        };
        let layout = Layout {
            place,
            window: window.unwrap_or(SIZE),
        };
        let drawn = previous.get_or_insert_with(|| Self::spawn(commands, pictures, layout));
        if drawn.layout != layout {
            for (id, node) in drawn.layers.into_iter().zip(layout.nodes(pictures.aspect)) {
                commands.entity(id).insert(node);
            }
            for (id, node) in drawn
                .margins
                .into_iter()
                .zip(layout.margins(pictures.aspect))
            {
                commands.entity(id).insert(node);
            }
            commands.entity(drawn.root).insert(layout.layer());
            drawn.layout = layout;
        }
        let elapsed = scene.fade_elapsed();
        if (elapsed - drawn.elapsed).abs() > f32::EPSILON {
            let background = opacity(elapsed, crate::login_scene::FADE_SECONDS);
            let logo = opacity(elapsed, LOGO_SECONDS);
            for (id, alpha) in drawn.layers.into_iter().zip([background, logo]) {
                commands
                    .entity(id)
                    .entry::<ImageNode>()
                    .and_modify(move |mut node| {
                        node.color.set_alpha(alpha);
                    });
            }
            for margin in drawn.margins {
                commands
                    .entity(margin)
                    .insert(BackgroundColor(CLEAR.with_alpha(background)));
            }
            drawn.elapsed = elapsed;
        }
    }

    fn spawn(commands: &mut Commands, pictures: &Pictures, layout: Layout) -> Self {
        let root = commands
            .spawn((
                layout.layer(),
                bevy::ui::FocusPolicy::Pass,
                bevy::picking::Pickable::IGNORE,
                Node {
                    position_type: PositionType::Absolute,
                    width: percent(100),
                    height: percent(100),
                    overflow: Overflow::clip(),
                    ..default()
                },
            ))
            .id();
        let margins = layout.margins(pictures.aspect).map(|node| {
            commands
                .spawn((
                    ChildOf(root),
                    node,
                    BackgroundColor(CLEAR),
                    bevy::ui::FocusPolicy::Pass,
                    bevy::picking::Pickable::IGNORE,
                ))
                .id()
        });
        let [sky, logo] = layout.nodes(pictures.aspect);
        let layers = [
            ("Login loading background", &pictures.background, sky),
            ("Marginal Advantage logo", &pictures.logo, logo),
        ]
        .map(|(name, image, node)| {
            commands
                .spawn((
                    Name::new(name),
                    ChildOf(root),
                    ImageNode::new(image.clone()).with_mode(NodeImageMode::Stretch),
                    node,
                    bevy::ui::FocusPolicy::Pass,
                    bevy::picking::Pickable::IGNORE,
                ))
                .id()
        });
        Self {
            root,
            layers,
            margins,
            layout,
            elapsed: 0.0,
        }
    }
}

fn opacity(elapsed: f32, seconds: f32) -> f32 {
    let remaining = (1.0 - elapsed / seconds).clamp(0.0, 1.0);
    remaining * remaining * (3.0 - 2.0 * remaining)
}
