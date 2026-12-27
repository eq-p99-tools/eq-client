//! `--bench`: a frame-time measurement of one fixed offline scene, for the
//! nightly performance run. Once the scene is ready the viewer waits out a
//! warm-up, then turns the camera one whole turn round the character at an
//! even pace while it records every frame's time, writes the figures as
//! JSON and ends the client.
//!
//! The run draws as fast as it can: no frame cap and no vsync, and it keeps
//! drawing at full pace without the window's focus, so the figures measure
//! the client's own work rather than the monitor or the desktop.

use crate::figures::Figures;
use bevy::prelude::*;
pub use eq_client_state::BenchConfig;
use std::time::Duration;

/// How long the scene may take to become ready before the run gives up.
const READY_LIMIT: Duration = Duration::from_secs(180);

/// Where the run is.
#[derive(Resource)]
struct Bench {
    config: BenchConfig,
    first_update: Option<Duration>,
    /// Real time since the app began, when the run gave up waiting.
    deadline: Duration,
    phase: Phase,
}

enum Phase {
    /// The scene is not ready yet.
    Waiting,
    /// Ready since this real time; measuring starts after the warm-up.
    WarmingUp { ready: Duration },
    /// Measuring since this real time, from this camera yaw.
    Measuring {
        started: Duration,
        ready_at: Duration,
        yaw: f32,
        frames: Vec<Duration>,
    },
    /// The figures are written; the client is ending.
    Done,
}

/// Sets the window and update pace a bench run needs, and its systems.
pub(crate) fn install(app: &mut App, config: BenchConfig, window: &mut Window) {
    window.present_mode = bevy::window::PresentMode::AutoNoVsync;
    app.insert_resource(bevy::winit::WinitSettings::continuous())
        .insert_resource(Bench {
            config,
            first_update: None,
            deadline: READY_LIMIT,
            phase: Phase::Waiting,
        })
        .add_systems(Update, turn_camera)
        .add_systems(Last, step);
}

/// A quiet frame can arrive before the preview sends the crowd, or while
/// the renderer is still adding actors. Do not time a partial population.
fn populated(requested: Option<u16>, rendered: usize, settled: bool) -> bool {
    requested.is_none_or(|count| rendered == usize::from(count) && settled)
}

/// Advances the run each frame: waits for the scene, warms up, records
/// the frame's time, and writes the figures at the end.
fn step(
    time: Res<Time<Real>>,
    mut bench: ResMut<Bench>,
    (online, front, loading): (
        Res<crate::online::OnlineState>,
        Res<crate::login::FrontEnd>,
        Option<Res<crate::loading::Loading>>,
    ),
    (settings, scene, nearby, actors): (
        Res<super::ViewerSettings>,
        Res<super::SceneInfo>,
        Res<crate::entities::NearbyEntities>,
        Query<&crate::entities::RemoteEntity>,
    ),
    cameras: Query<&crate::camera::OrbitCamera>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    mut exit: MessageWriter<AppExit>,
) {
    let now = time.elapsed();
    let covered = loading.is_some_and(|loading| loading.covered());
    let ready = super::capture_request::screenshot_ready(&front, &online, covered);
    let Bench {
        config,
        first_update,
        deadline,
        phase,
    } = &mut *bench;
    let first_update = first_update.get_or_insert_with(|| config.launched.elapsed());
    let complete = populated(config.crowd, nearby.rendered.len(), nearby.settled());
    if matches!(phase, Phase::WarmingUp { .. } | Phase::Measuring { .. }) && !complete {
        error!("Bench: the crowd changed during the run");
        *phase = Phase::Done;
        exit.write(AppExit::error());
        return;
    }
    match phase {
        Phase::Waiting if ready && complete => {
            if config.crowd.is_some()
                && nearby
                    .rendered
                    .values()
                    .any(|&root| actors.get(root).ok().and_then(|actor| actor.feet).is_none())
            {
                error!("Bench: at least one actor has no model");
                *phase = Phase::Done;
                exit.write(AppExit::error());
                return;
            }
            info!("Bench: ready with {} nearby actors", nearby.rendered.len());
            *phase = Phase::WarmingUp { ready: now };
        }
        Phase::Waiting if now >= *deadline => {
            error!("Bench: the scene was not ready in time");
            *phase = Phase::Done;
            exit.write(AppExit::error());
        }
        Phase::WarmingUp { ready } if now.saturating_sub(*ready) >= config.warmup => {
            info!("Bench: measuring for {:?}", config.measure);
            *phase = Phase::Measuring {
                started: now,
                ready_at: *ready,
                yaw: cameras.iter().next().map_or(0.0, |camera| camera.yaw),
                frames: Vec::new(),
            };
        }
        Phase::Measuring {
            started,
            frames,
            ready_at,
            ..
        } => {
            frames.push(time.delta());
            if now.saturating_sub(*started) < config.measure {
                return;
            }
            let size = windows.single().map_or((0, 0), |window| {
                (window.physical_width(), window.physical_height())
            });
            let written = Figures::of(frames)
                .map(|figures| {
                    let mut value = figures.json(&scene.zone_name, settings.0.build_identity, size);
                    value["first_update_ms"] = (first_update.as_secs_f64() * 1000.0).into();
                    value["population_ms"] = (ready_at.as_secs_f64() * 1000.0).into();
                    value["nearby"] = nearby.rendered.len().into();
                    value
                })
                .ok_or_else(|| "no frames were drawn".to_owned())
                .and_then(|value| {
                    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
                })
                .and_then(|text| {
                    std::fs::write(&config.output, text).map_err(|error| error.to_string())
                });
            *phase = Phase::Done;
            match written {
                Ok(()) => {
                    info!("Bench: figures written to {}", config.output.display());
                    exit.write(AppExit::Success);
                }
                Err(error) => {
                    error!("Bench: the figures could not be written: {error}");
                    exit.write(AppExit::error());
                }
            }
        }
        _ => {}
    }
}

/// While measuring, turns the camera one whole turn round the character at
/// an even pace over the measured time, so every run sees the same views.
fn turn_camera(
    time: Res<Time<Real>>,
    bench: Res<Bench>,
    mut cameras: Query<&mut crate::camera::OrbitCamera>,
) {
    let Phase::Measuring { started, yaw, .. } = bench.phase else {
        return;
    };
    let measure = bench.config.measure.as_secs_f32().max(f32::EPSILON);
    let turned = (time.elapsed().saturating_sub(started).as_secs_f32() / measure).min(1.0);
    for mut camera in &mut cameras {
        camera.yaw = yaw + std::f32::consts::TAU * turned;
    }
}

#[cfg(test)]
mod tests {
    use super::populated;

    #[test]
    fn bench_crowd_waits_for_exactly_the_requested_number_to_settle() {
        assert!(populated(None, 0, false));
        assert!(!populated(Some(120), 0, true));
        assert!(!populated(Some(120), 119, true));
        assert!(!populated(Some(120), 120, false));
        assert!(populated(Some(120), 120, true));
        assert!(!populated(Some(120), 121, true));
    }
}
