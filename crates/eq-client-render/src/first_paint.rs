//! A short-lived CPU painting while Windows starts the graphics device.
//! The game window opens normally. Nothing here controls input or a login.
use bevy::{ecs::system::NonSendMarker, prelude::*, window::PrimaryWindow};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use crate::{
    login_scene::{CoverUnavailable, LoginScene},
    programs::Painting,
};

mod matching;
pub(crate) use matching::FrameCheck;
mod native;
mod picture;

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

pub(crate) fn angle() -> Option<f32> {
    START
        .get()
        .map(|t| (t.elapsed().as_secs_f32() / 1.2).fract() * std::f32::consts::TAU)
}

const LIMIT: Duration = crate::login_scene::FALLBACK_AFTER;
const OVERLAP: Duration = Duration::from_millis(100);

// The CLI and the renderer run on the same thread. Hand the decoded images
// and placement to the viewer exactly once, or retire them on startup error.
thread_local! {
    static OPENING: std::cell::RefCell<Option<Opening>> = const {std::cell::RefCell::new(None)};
}

struct Opening {
    cover: Cover,
    plan: native::Plan,
    look: crate::login::LoginLook,
    placement: Option<crate::window_size::Placement>,
    closed: mpsc::Receiver<()>,
}

impl Opening {
    fn take() -> Option<Self> {
        OPENING.with_borrow_mut(Option::take)
    }
}

/// Begin the interactive Windows login picture before installation and
/// renderer setup. The clock starts on entry to the executable's main.
pub fn begin_login_picture(
    start: Instant,
    directory: Option<&std::path::Path>,
    position: Option<(i32, i32)>,
    size: Option<(u32, u32)>,
) {
    let selected = start.elapsed();
    let cover = Cover::default();
    let (tx, rx) = mpsc::sync_channel(1);
    let clock = cover.signal.clone();
    let look = crate::login::LoginLook::preparing(move |images| {
        let _ = clock.decoded.set(start.elapsed());
        if !clock.stop.load(Ordering::Acquire)
            && let Some(art) = picture::Art::sample(images)
        {
            let _ = tx.try_send(art);
        }
    });
    let placement = directory
        .filter(|_| position.is_none() && size.is_none())
        .map(crate::window_size::Placement::read);
    let initial = crate::window_size::initial(placement.as_ref(), position, size);
    let Ok(plan) = native::initial(initial) else {
        return;
    };
    let _ = cover
        .signal
        .launched
        .set((start, selected, start.elapsed()));
    let (done, closed) = mpsc::sync_channel(1);
    let guard = Guard(cover.signal.clone());
    let result = std::thread::Builder::new()
        .name("Opening picture".into())
        .spawn(move || {
            if let Ok(art) = rx.recv_timeout(LIMIT)
                && let Err(error) = native::show(&guard.0, plan.surface, start, art)
            {
                eprintln!("Could not draw the opening picture: {error}");
            }
            drop(guard);
            let _ = done.try_send(());
        });
    if result.is_ok() {
        OPENING.with_borrow_mut(|slot| {
            *slot = Some(Opening {
                cover,
                plan,
                look,
                placement,
                closed,
            });
        });
    }
}

/// An installation or settings error must never have a cover in front of it.
pub fn cancel_login_picture() {
    if let Some(opening) = Opening::take() {
        opening.cover.signal.stop();
        let _ = opening.closed.recv_timeout(Duration::from_millis(250));
    }
}

pub(super) fn attach(app: &mut App, window: &mut Window) -> Option<crate::login::LoginLook> {
    let opening = Opening::take()?;
    opening.plan.place(window);
    app.add_systems(PreStartup, desktop_scale);
    if let Some(placement) = opening.placement {
        app.insert_resource(placement);
    }
    app.insert_resource(opening.cover)
        .init_resource::<FrameCheck>();
    install(app);
    Some(opening.look)
}

// Only creation needs a physical request. Use the actual desktop scale
// for layout and all later resizes, including window_size::settle.
fn desktop_scale(mut windows: Query<&mut Window, With<PrimaryWindow>>) {
    if let Ok(mut window) = windows.single_mut() {
        window.resolution.set_scale_factor_override(None);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Area {
    origin: IVec2,
    size: UVec2,
}

#[derive(Default)]
struct Signal {
    launched: std::sync::OnceLock<(Instant, Duration, Duration)>,
    first_render: std::sync::OnceLock<Duration>,
    decoded: std::sync::OnceLock<Duration>,
    drawn: std::sync::OnceLock<Duration>,
    reference: Mutex<Option<matching::Reference>>,
    placed: AtomicBool,
    stop: AtomicBool,
    closed: AtomicBool,
}

impl Signal {
    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    fn finished(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

struct Guard(Arc<Signal>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::Release);
    }
}

#[derive(Resource, Default)]
pub(crate) struct Cover {
    signal: Arc<Signal>,
    maximizing: bool,
}

impl Cover {
    pub(crate) fn maximizing(&mut self) {
        self.maximizing = true;
    }

    // Extraction follows Last, where bevy_winit applies the saved normal
    // bounds and then maximizes on the window thread. The timer need not
    // witness that intermediate state before respecting a player's Restore.
    pub(crate) fn after_window_changes(&self) {
        if self.maximizing {
            self.signal.placed.store(true, Ordering::Release);
        }
    }

    #[cfg(test)]
    pub(crate) fn placed(&self) -> bool {
        self.signal.placed.load(Ordering::Acquire)
    }
}

impl Drop for Cover {
    fn drop(&mut self) {
        self.signal.stop();
    }
}

pub(crate) fn install(app: &mut App) {
    app.add_systems(PostUpdate, handoff.run_if(resource_exists::<Cover>));
}

fn area(entity: Entity) -> Option<Area> {
    bevy::winit::WINIT_WINDOWS.with_borrow(|windows| {
        let window = windows.get_window(entity)?;
        if window.is_minimized() == Some(true) || window.is_visible() == Some(false) {
            return Some(Area {
                origin: IVec2::ZERO,
                size: UVec2::ZERO,
            });
        }
        let p = window.inner_position().ok()?;
        let size = window.inner_size();
        Some(Area {
            origin: IVec2::new(p.x, p.y),
            size: UVec2::new(size.width, size.height),
        })
    })
}

fn handoff(
    mut commands: Commands,
    cover: Res<Cover>,
    (scene, unavailable): (Res<LoginScene>, Option<Res<CoverUnavailable>>),
    windows: Query<(Entity, &Window), With<PrimaryWindow>>,
    mut check: Option<ResMut<FrameCheck>>,
    mut painted: Query<&mut Painting>,
    _main: NonSendMarker,
) {
    let mut painting = painted.single_mut().ok();
    if cover.signal.finished() {
        // Old render callbacks hold their own copy of the receipt.
        if let Some(ref mut art) = painting {
            art.restart();
        }
        commands.remove_resource::<Cover>();
        commands.remove_resource::<FrameCheck>();
        if let Some((start, arguments, placement)) = cover.signal.launched.get() {
            info!(
                ?arguments, ?placement, decoded=?cover.signal.decoded.get(),
                first_cpu_draw=?cover.signal.drawn.get(),
                first_gpu_observed=?cover.signal.first_render.get(), handoff=?start.elapsed(),
                "Opening times since entering main"
            );
        }
        return;
    }
    let Ok((entity, window)) = windows.single() else {
        cover.signal.stop();
        return;
    };
    let size = area(entity).map_or_else(|| window.resolution.physical_size(), |bounds| bounds.size);
    if size.min_element() == 0 {
        cover.signal.stop();
        return;
    }
    // During automatic login the painting draws without a live scene.
    // Still wait for its first rendered frames before lifting the CPU cover.
    let painted = painting.is_some();
    let presented = painting.and_then(|art| art.displayed());
    if presented.is_some()
        && let Some((start, ..)) = cover.signal.launched.get()
    {
        cover.signal.first_render.get_or_init(|| start.elapsed());
    }
    if unavailable.is_some()
        || (!painted && !scene.opening() && !scene.lake())
        || presented.is_some_and(|elapsed| {
            check
                .as_mut()
                .is_none_or(|check| check.ready(&mut commands, &cover, size))
                && elapsed >= OVERLAP
        })
    {
        cover.signal.stop();
    }
}

#[cfg(test)]
impl Cover {
    pub(crate) fn stopped(&self) -> bool {
        self.signal.stop.load(Ordering::Acquire)
    }
    pub(crate) fn closed(&self) {
        self.signal.closed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_either_side_of_the_first_window_does_not_need_another_update() {
        let cover = Cover::default();
        let signal = cover.signal.clone();
        let guard = Guard(signal.clone());
        assert!(!signal.finished());
        drop(cover);
        assert!(signal.stop.load(Ordering::Acquire));
        drop(guard);
        assert!(signal.finished());
    }
}
