//! The Titanium camera samples three translations for each rendered frame.
use super::OrbitCamera;
use bevy::prelude::*;
use std::time::{Duration, Instant};

pub(crate) fn install(app: &mut App) {
    app.init_resource::<Shake>().add_systems(
        PostUpdate,
        draw.after(bevy::transform::TransformSystems::Propagate)
            .before(bevy::camera::visibility::VisibilitySystems::UpdateFrusta),
    );
}

#[derive(Resource)]
pub(crate) struct Shake {
    epoch: Option<Instant>,
    previous_tick: u128,
    remaining_ms: u128,
    intensity: f32,
    random: u32,
}

impl Default for Shake {
    fn default() -> Self {
        Self {
            epoch: None,
            previous_tick: 0,
            remaining_ms: 0,
            intensity: 0.,
            random: 1,
        }
    }
}

impl Shake {
    pub(crate) fn clear(&mut self) {
        self.remaining_ms = 0;
        self.intensity = 0.;
    }

    // eqgame.exe 0x45c1bc and 0x56fc58: a weaker request is discarded.
    // Only a request longer than the remaining timer restarts its clock.
    pub(crate) fn receive(&mut self, duration: Duration, intensity: f32, now: Instant) {
        if !intensity.is_finite() || intensity < self.intensity {
            return;
        }
        if duration.as_millis() > self.remaining_ms {
            self.remaining_ms = duration.as_millis();
            self.previous_tick = self.tick(now);
        }
        self.intensity = intensity;
    }

    fn tick(&mut self, now: Instant) -> u128 {
        now.saturating_duration_since(*self.epoch.get_or_insert(now))
            .as_millis()
    }

    // eqgame.exe 0x60f5eb, 0x56fcd8: each axis consumes its own 15-bit
    // sample. A local generator keeps camera noise separate from gameplay.
    fn axis(&mut self) -> f32 {
        self.random = self.random.wrapping_mul(214_013).wrapping_add(2_531_011);
        let [_, _, lo, hi] = self.random.to_le_bytes();
        let sample = u16::from_le_bytes([lo, hi & 0x7f]);
        (f32::from(sample) * (1. / 32767.) - 0.5) * self.intensity
    }

    fn offset(&mut self, now: Instant) -> Option<Vec3> {
        if self.remaining_ms == 0 {
            return None;
        }
        // eqgame.exe 0x56fd2f..0x56fd72: emit this frame before consuming
        // its elapsed milliseconds. Exact equality leaves the amplitude
        // register alone; overshoot clears it as well as the timer.
        let vector = [self.axis(), self.axis(), self.axis()];
        let tick = self.tick(now);
        let elapsed = tick.saturating_sub(self.previous_tick);
        self.previous_tick = tick;
        if elapsed > self.remaining_ms {
            self.clear();
        } else {
            self.remaining_ms -= elapsed;
        }
        Some(Vec3::from_array(eq_client_core::render_vector(vector)))
    }
}

// The main camera is an unparented entity. Its local transform is the
// resting pose even in detached mode. Build the global draw pose afresh;
// neither input nor the next camera sample integrates the last offset.
fn draw(
    (mut shake, clock): (ResMut<Shake>, crate::real_clock::RealClock),
    mut cameras: Query<(&Transform, &mut GlobalTransform), With<OrbitCamera>>,
    mut restore: Local<bool>,
) {
    let Ok((base, mut view)) = cameras.single_mut() else {
        return;
    };
    let offset = shake.offset(clock.now());
    if offset.is_some() || *restore {
        *view = GlobalTransform::from(
            base.with_translation(base.translation + offset.unwrap_or_default()),
        );
    }
    *restore = offset.is_some();
}

#[cfg(test)]
mod tests;
