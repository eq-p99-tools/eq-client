//! Our login painting. Both layers let input through. They fade
//! together when the live scene opens, or stays put when the scene is off.
use super::{LoginScene, SIZE};
use crate::login_scene::OpeningCover as Place;
use bevy::prelude::*;

/// The logo's design box without its shadow, the most it takes of the
/// height and the colour at the edge of the background.
const DESIGN: (f32, f32, f32) = (1240.0, 760.0, 0.54);
pub(crate) const CLEAR: Color = Color::srgb_u8(6, 20, 28);
const MARGIN: f32 = 40.0;
const LOGO_SECONDS: f32 = crate::login_scene::FADE_SECONDS;

type Read = std::thread::JoinHandle<image::ImageResult<[Image; 2]>>;

/// Compressed bytes in the executable. The cover reads them only on opening.
pub(super) struct Files {
    pub(super) background: &'static [u8],
    pub(super) logo: &'static [u8],
    early: std::sync::Mutex<Option<Read>>,
}

impl Default for Files {
    // Keep one copy of the embedded painting across code generation units.
    // Inlining the constructor duplicates both image files in the Windows build.
    #[inline(never)]
    fn default() -> Self {
        Self {
            background: include_bytes!("loading/background.jpg"),
            logo: include_bytes!("loading/logo.png"),
            early: default(),
        }
    }
}

impl Files {
    pub(super) fn prepare(preview: impl FnOnce(&[Image; 2]) + Send + 'static) -> Self {
        let mut files = Self::default();
        let (sky, title) = (files.background, files.logo);
        let read = std::thread::Builder::new()
            .name("login painting".into())
            .spawn(move || {
                let images = Pictures::decode(sky, title)?;
                preview(&images);
                Ok(images)
            });
        if let Ok(job) = read {
            files.early = std::sync::Mutex::new(Some(job));
        }
        files
    }
}

/// Dropping the cover releases both decoded images.
struct Pictures {
    background: Handle<Image>,
    logo: Handle<Image>,
    aspect: f32,
}

impl Pictures {
    fn decode(sky: &[u8], title: &[u8]) -> image::ImageResult<[Image; 2]> {
        let read = |bytes: &[u8]| -> image::ImageResult<Image> {
            let pixels = image::load_from_memory(bytes)?.into_rgba8();
            let mut image = crate::sheets::image(pixels);
            image.sampler = bevy::image::ImageSampler::linear();
            Ok(image)
        };
        // Don't register either layer unless both can be drawn.
        Ok([read(sky)?, read(title)?])
    }

    fn read(images: &mut crate::sheets::Art, files: &Files) -> image::ImageResult<Self> {
        let started = std::time::Instant::now();
        let job = files
            .early
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let [background, logo] = job
            .and_then(|job| job.join().ok())
            .unwrap_or_else(|| Self::decode(files.background, files.logo))?;
        info!(wait=?started.elapsed(),"Login painting decoded");
        let size = background.size_f32();
        Ok(Self {
            background: images.add(background),
            logo: images.add(logo),
            aspect: size.x / size.y,
        })
    }
}

pub(crate) fn opening_logo(view: Vec2) -> Vec2 {
    let (wide, tall, limit) = DESIGN;
    let scale = (0.9 * view.x / wide).min(limit * view.y / tall);
    Vec2::new(wide + 2.0 * MARGIN, tall + 2.0 * MARGIN) * scale
}

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    place: Place,
    window: (f32, f32),
    /// Seconds left to ease the logo into the corner.
    moving: Option<f32>,
}

impl Layout {
    /// Fit the background to the height and crop from each side equally.
    /// The shadow reaches past the logo's design box on all four sides.
    fn nodes(self, aspect: f32) -> [Node; 2] {
        let (width, height) = self.window;
        let (wide, tall, _) = DESIGN;
        let full = (wide + 2.0 * MARGIN, tall + 2.0 * MARGIN);
        let background = height * aspect;
        let bounds = |place| {
            if place == Place::Lake {
                // Keep clear even of the wider plain login panel.
                let inset = height.min(width) * 0.02;
                let space = (width - 460.0) * 0.5 - 2.0 * inset;
                let scale = (space.max(0.0) / full.0).min(height * 0.18 / full.1);
                Vec4::new(inset, inset, full.0 * scale, full.1 * scale)
            } else {
                let Vec2 { x: w, y: h } = opening_logo(Vec2::new(width, height));
                Vec4::new((width - w) * 0.5, (height - h) * 0.5, w, h)
            }
        };
        let mut logo = bounds(self.place);
        if let Some(left) = self.moving {
            logo = logo.lerp(
                bounds(Place::Centre),
                opacity(LOGO_SECONDS - left, LOGO_SECONDS),
            );
        }
        [
            super::at((width - background) * 0.5, 0.0, background, height),
            super::at(logo.x, logo.y, logo.z, logo.w),
        ]
    }

    /// Past 32:9 the picture leaves these margins uncovered. Give just
    /// those pixels the edge colour, so the fade never shades the scene twice.
    fn margins(self, aspect: f32) -> [Node; 2] {
        let (width, height) = self.window;
        let gap = ((width - height * aspect) * 0.5).max(0.0);
        [0.0, width - gap].map(|x| super::at(x, 0.0, gap, height))
    }

    fn set_layer(self, commands: &mut Commands, root: Entity) {
        let screen = crate::windows::Layer::Screen.base();
        let layer = match self.place {
            Place::Centre => screen,
            Place::Lake => screen - 2,
        };
        commands
            .entity(root)
            .insert((GlobalZIndex(layer), self.place));
    }
}

/// A small gold comet below the lettering. It never participates in picking.
struct Activity {
    root: Entity,
    dots: [(Entity, Color); 12],
    angle: f32,
}

impl Activity {
    fn spawn(commands: &mut Commands, parent: Entity) -> Self {
        let root = commands
            .spawn((
                Name::new("Login activity"),
                GlobalZIndex(crate::windows::Layer::Screen.base() + 2),
                ChildOf(parent),
                Node {
                    position_type: PositionType::Absolute,
                    left: percent(50),
                    top: percent(87),
                    width: px(36),
                    height: px(36),
                    margin: UiRect::all(px(-18)),
                    ..default()
                },
                UiTransform::default(),
                bevy::ui::FocusPolicy::Pass,
                bevy::picking::Pickable::IGNORE,
            ))
            .id();
        let dots = std::array::from_fn(|index| {
            let step = f32::from(u16::try_from(index).unwrap_or_default());
            let intensity = (step + 1.0) / 12.0;
            let angle = step * std::f32::consts::TAU / 12.0;
            let size = 2.5 + 3.5 * intensity;
            let centre = 18.0 - size / 2.0;
            let tint = Color::srgba(
                1.0,
                0.60 + 0.32 * intensity,
                0.10 + 0.54 * intensity,
                0.14 + 0.86 * intensity,
            );
            let node = Node {
                border_radius: BorderRadius::all(percent(50)),
                ..super::at(
                    centre + 14.0 * angle.cos(),
                    centre + 14.0 * angle.sin(),
                    size,
                    size,
                )
            };
            let dot = commands
                .spawn((
                    ChildOf(root),
                    node,
                    BackgroundColor(tint),
                    bevy::ui::FocusPolicy::Pass,
                    bevy::picking::Pickable::IGNORE,
                ))
                .id();
            (dot, tint)
        });
        Self {
            root,
            dots,
            angle: 0.0,
        }
    }

    fn advance(&mut self, commands: &mut Commands, delta: f32, alpha: f32) {
        self.angle =
            (self.angle + delta.min(0.1) * std::f32::consts::TAU / 1.2) % std::f32::consts::TAU;
        #[cfg(windows)]
        if let Some(angle) = crate::first_paint::angle() {
            self.angle = angle;
        }
        commands
            .entity(self.root)
            .insert(UiTransform::from_rotation(Rot2::radians(self.angle)));
        if alpha < 1.0 {
            for (id, tint) in self.dots {
                commands
                    .entity(id)
                    .insert(BackgroundColor(tint.with_alpha(tint.alpha() * alpha)));
            }
        }
    }
}

/// The cover lasts across form redraws and leaves as soon as login ends.
pub(crate) struct Drawn {
    root: Entity,
    layers: [Entity; 2],
    activity: Option<Activity>,
    overlay: Option<Entity>,
    background: Handle<Image>,
    margins: [Entity; 2],
    layout: Layout,
    aspect: f32,
    elapsed: f32,
}

impl Drawn {
    pub(super) fn present(
        previous: &mut Option<Self>,
        commands: &mut Commands,
        art: &mut crate::sheets::Art,
        files: &Files,
        place: Option<Place>,
        window: Option<(f32, f32)>,
        (scene, delta): (&LoginScene, f32),
    ) {
        let Some(place) = place else {
            if let Some(old) = previous.take() {
                commands.entity(old.root).despawn();
            }
            return;
        };
        // Once the live scene is fading in, finish that transition over
        // whichever screen is current. Starting a slide now would put an
        // opaque copy of the painting over the partially revealed scene.
        let place = previous
            .as_ref()
            .filter(|_| scene.fade_elapsed() > 0.0)
            .map_or(place, |old| old.layout.place);
        // Only a transition from the opening to the still lake moves the
        // logo. A visit that begins on the lake starts in the corner.
        let moving = previous.as_ref().and_then(|old| {
            if place != Place::Lake {
                return None;
            }
            if old.layout.place != place {
                return Some(LOGO_SECONDS);
            }
            let left = old.layout.moving?;
            let left = left - delta.min(crate::login_scene::MAX_FADE_STEP);
            (left > 0.0).then_some(left)
        });
        let layout = Layout {
            place,
            window: window.unwrap_or(SIZE),
            moving,
        };
        let drawn = if let Some(drawn) = previous {
            drawn
        } else {
            let pictures = match Pictures::read(art, files) {
                Ok(pictures) => pictures,
                Err(error) => {
                    warn!("Could not read the loading artwork: {error}");
                    commands.insert_resource(crate::login_scene::CoverUnavailable);
                    return;
                }
            };
            previous.insert(Self::spawn(commands, &pictures, layout))
        };
        if drawn.layout != layout {
            for (id, node) in drawn.layers.into_iter().zip(layout.nodes(drawn.aspect)) {
                commands.entity(id).insert(node);
            }
            for (id, node) in drawn.margins.into_iter().zip(layout.margins(drawn.aspect)) {
                commands.entity(id).insert(node);
            }
            layout.set_layer(commands, drawn.root);
            drawn.layout = layout;
        }
        drawn.transition(commands, delta, scene);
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

    fn transition(&mut self, commands: &mut Commands, delta: f32, scene: &LoginScene) {
        let place = self.layout.place;
        let fallback = self
            .layout
            .moving
            .map(|left| opacity(LOGO_SECONDS - left, LOGO_SECONDS));
        if place == Place::Centre || fallback.is_some() {
            let alpha = fallback
                .unwrap_or_else(|| opacity(scene.fade_elapsed(), crate::login_scene::FADE_SECONDS));
            self.activity
                .get_or_insert_with(|| Activity::spawn(commands, self.root))
                .advance(commands, delta, alpha);
        } else if let Some(activity) = self.activity.take() {
            commands.entity(activity.root).despawn();
        }
        // On fallback the lake itself stays still. Fade a copy above the
        // controls while the same lettering eases to its resting place.
        let title = self.layers[1];
        if let Some(alpha) = fallback {
            let screen = crate::windows::Layer::Screen.base();
            let overlay = *self.overlay.get_or_insert_with(|| {
                commands.entity(title).insert(GlobalZIndex(screen + 2));
                commands
                    .spawn((
                        ChildOf(self.root),
                        GlobalZIndex(screen + 1),
                        bevy::ui::FocusPolicy::Pass,
                        bevy::picking::Pickable::IGNORE,
                    ))
                    .id()
            });
            let mut tint = Color::WHITE;
            tint.set_alpha(alpha);
            let [sky, _] = self.layout.nodes(self.aspect);
            commands.entity(overlay).insert((
                sky,
                ImageNode {
                    color: tint,
                    ..ImageNode::new(self.background.clone()).with_mode(NodeImageMode::Stretch)
                },
            ));
        } else if let Some(overlay) = self.overlay.take() {
            commands.entity(overlay).despawn();
            commands.entity(title).remove::<GlobalZIndex>();
        }
    }

    fn spawn(commands: &mut Commands, pictures: &Pictures, layout: Layout) -> Self {
        let root = commands
            .spawn((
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
        layout.set_layer(commands, root);
        commands
            .entity(root)
            .insert(crate::programs::Painting::new([
                pictures.background.id(),
                pictures.logo.id(),
            ]));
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
            activity: None,
            overlay: None,
            background: pictures.background.clone(),
            margins,
            layout,
            aspect: pictures.aspect,
            elapsed: 0.0,
        }
    }
}

fn opacity(elapsed: f32, seconds: f32) -> f32 {
    let remaining = (1.0 - elapsed / seconds).clamp(0.0, 1.0);
    remaining * remaining * (3.0 - 2.0 * remaining)
}
