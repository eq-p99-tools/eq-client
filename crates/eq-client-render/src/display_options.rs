//! Display-only options that operate on the camera and drawn actor roots.
use crate::{OrbitCamera, entities::RemoteEntity, online::OnlineState, options::OptionsState};
use bevy::{
    asset::embedded_asset,
    core_pipeline::{
        Core3dSystems,
        fullscreen_material::{FullscreenMaterial, FullscreenMaterialPlugin},
        tonemapping::tonemapping,
    },
    ecs::schedule::ScheduleConfigs,
    ecs::system::BoxedSystem,
    prelude::*,
    render::{extract_component::ExtractComponent, render_resource::ShaderType},
    shader::ShaderRef,
};
use eq_client_core::options::Presentation;

/// Gamma runs once on the completed world image. It is neutral at 1.0.
#[derive(Component, Clone, Copy, Default, ExtractComponent, ShaderType)]
struct Gamma {
    exponent: f32,
}

impl FullscreenMaterial for Gamma {
    fn fragment_shader() -> ShaderRef {
        "embedded://eq_client_render/display_gamma.wgsl".into()
    }

    fn schedule_configs(system: ScheduleConfigs<BoxedSystem>) -> ScheduleConfigs<BoxedSystem> {
        system.in_set(Core3dSystems::PostProcess).after(tonemapping)
    }
}

mod sky;
pub(super) use sky::{Sky, refresh_sky};

fn install_gamma(app: &mut App) {
    embedded_asset!(app, "display_gamma.wgsl");
    app.add_plugins(FullscreenMaterialPlugin::<Gamma>::default())
        .add_systems(Update, apply_gamma.in_set(crate::Stage::Present));
}

pub(super) fn install(app: &mut App) {
    sky::install(app);
    install_gamma(app);
    app.add_systems(
        Update,
        clip_actors
            .in_set(crate::Stage::Scene)
            .after(crate::entities::interpolate),
    );
}

fn gamma_exponent(value: u16) -> f32 {
    100.0 / f32::from(value.clamp(50, 200))
}

#[allow(clippy::needless_pass_by_value)] // Systems take value wrappers.
fn apply_gamma(
    mut commands: Commands,
    options: Res<OptionsState>,
    mut view: Query<(Entity, Option<&mut Gamma>), With<OrbitCamera>>,
) {
    let value = options.options.presentation.gamma;
    for (entity, current) in &mut view {
        let wanted = gamma_exponent(value);
        match current {
            Some(_) if value == 100 => {
                commands.entity(entity).remove::<Gamma>();
            }
            Some(mut gamma) if (gamma.exponent - wanted).abs() > f32::EPSILON => {
                gamma.exponent = wanted;
            }
            None if value != 100 => {
                commands.entity(entity).insert(Gamma { exponent: wanted });
            }
            _ => {}
        }
    }
}

/// A separate radial draw cull inside the scene's existing view distance.
/// The 100% setting leaves the existing frustum and actor streaming alone.
#[allow(clippy::needless_pass_by_value, clippy::type_complexity)] // System parameters.
fn clip_actors(
    options: Res<OptionsState>,
    settings: Res<crate::ViewerSettings>,
    online: Res<OnlineState>,
    view: Query<&Transform, With<OrbitCamera>>,
    mut actors: Query<(&RemoteEntity, &Transform, &mut Visibility), Without<OrbitCamera>>,
) {
    let share = options.options.presentation.actor_clip;
    let limit_squared = (share < 100).then(|| {
        let reach = crate::camera::clip_distance(
            settings.0.installed_client,
            &options.options,
            online.world(),
        )
        .unwrap_or(eq_client_assets::camera::FarPlane::UNCLIPPED);
        (reach * f32::from(share) / 100.0).powi(2)
    });
    let eye = view.single().ok().map(|camera| camera.translation);
    for (actor, transform, mut visibility) in &mut actors {
        // A boat or lift is part of the scene in its own right.
        let hidden = limit_squared.zip(eye).is_some_and(|(limit, eye)| {
            transform.translation.distance_squared(eye) > limit
                && online.world().carriers().latest(actor.id).is_none()
        });
        visibility.set_if_neq(if hidden {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        });
    }
}

/// Distant actors use a coarser skeletal update. The animation clock and
/// gesture selection continue on every frame; own/preview poses stay at 30 Hz.
pub(super) fn pose_interval(presentation: Option<&Presentation>, distance: Option<f32>) -> f32 {
    let reduced = presentation
        .filter(|presentation| presentation.lod)
        .zip(distance)
        .is_some_and(|(presentation, distance)| {
            distance > 30.0 + 2.0 * f32::from(presentation.lod_bias)
        });
    if reduced { 0.1 } else { 1.0 / 30.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_gamma_is_neutral_in_the_middle_and_adjusts_luminance_both_ways() {
        let pixel = 0.25_f32;
        assert!(pixel.powf(gamma_exponent(50)) < pixel);
        assert!((pixel.powf(gamma_exponent(100)) - pixel).abs() < f32::EPSILON);
        assert!(pixel.powf(gamma_exponent(200)) > pixel);
    }

    #[test]
    fn model_lod_bias_changes_only_distant_remote_pose_frequency() {
        let mut options = eq_client_core::options::Options::default();
        options.set(eq_client_core::options::Toggle::LevelOfDetail, true);
        options.set_level(eq_client_core::options::Level::LodBias, 10);
        let settings = options.presentation;
        assert!(pose_interval(Some(&settings), Some(120.0)) > 1.0 / 30.0);
        let mut high_bias = settings;
        high_bias.lod_bias = 100;
        for (settings, distance) in [(settings, None), (high_bias, Some(120.0))] {
            assert!((pose_interval(Some(&settings), distance) - 1.0 / 30.0).abs() < f32::EPSILON);
        }
    }
}

#[cfg(test)]
mod gpu_probe;
