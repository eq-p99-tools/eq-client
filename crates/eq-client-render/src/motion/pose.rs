//! Observed motion played with its accepted sample. Velocity selects poses;
//! positions preserve the traversed arc and optionally describe frame history.
//! Neither changes the physics, permissions or position-update schedule.

use bevy::prelude::*;

/// Motion at the drawn point of an own-player sample, in units a second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Snapshot {
    pub horizontal: Vec2,
    pub vertical: f32,
}

/// The velocity history of one collision-checked sample. Interpolating its
/// snapshots preserves a short rising pose even when the sample's endpoint
/// has already passed it. No animation event or minimum hold is introduced.
#[derive(Clone, Debug, Default)]
pub(super) struct Path {
    velocities: Vec<(f32, Snapshot)>,
    positions: Vec<(f32, Vec3)>,
    physical_arc: bool,
    #[cfg(test)]
    pub(super) test_steps: Vec<(Vec3, Vec3)>,
}

impl Path {
    pub(super) fn push(&mut self, seconds: f32, snapshot: Snapshot) {
        self.velocities.push((seconds, snapshot));
    }

    pub(super) fn at(&self, seconds: f32) -> Option<Snapshot> {
        let &(mut before, mut snapshot) = self.velocities.first()?;
        for &(after, next) in self.velocities.iter().skip(1) {
            if seconds < after {
                let share = ((seconds - before) / (after - before)).clamp(0.0, 1.0);
                return Some(Snapshot {
                    horizontal: snapshot.horizontal.lerp(next.horizontal, share),
                    vertical: snapshot.vertical + (next.vertical - snapshot.vertical) * share,
                });
            }
            before = after;
            snapshot = next;
        }
        Some(snapshot)
    }

    /// Retains a genuine completed wet-frame origin for accepted playback.
    /// A proposed or refused prefix must never enter the display queue.
    pub(super) fn completed_position(&mut self, seconds: f32, origin: Vec3) {
        self.positions.push((seconds, origin));
        self.physical_arc = true;
    }

    pub(super) fn position(&mut self, seconds: f32, position: Vec3, airborne: bool) {
        self.positions.push((seconds, position));
        self.physical_arc |= airborne;
    }

    /// Convert measured feet to the actor origin once, keeping the exact
    /// accepted endpoints. A clipped zone-line endpoint drops this path.
    pub(super) fn origins(&mut self, offset: f32, from: Vec3, to: Vec3, span: f32) {
        for (_, position) in &mut self.positions {
            position.y += offset;
        }
        if let Some(first) = self.positions.first_mut() {
            first.1 = from;
        }
        if let Some(&(at, last)) = self.positions.last() {
            if at < span {
                self.positions.push((span, last));
            }
            if let Some(last) = self.positions.last_mut() {
                *last = (span, to);
            }
        }
    }

    pub(super) fn has_positions(&self) -> bool {
        self.physical_arc && self.positions.len() >= 2
    }

    pub(super) fn clear_positions(&mut self) {
        self.positions.clear();
        self.physical_arc = false;
    }

    pub(super) fn position_at(&self, seconds: f32, from: Vec3, to: Vec3) -> Option<Vec3> {
        if !self.has_positions()
            || self.positions.first()?.1 != from
            || self.positions.last()?.1 != to
        {
            return None;
        }
        for pair in self.positions.windows(2) {
            if seconds < pair[1].0 {
                let share = ((seconds - pair[0].0) / (pair[1].0 - pair[0].0)).clamp(0.0, 1.0);
                return Some(pair[0].1.lerp(pair[1].1, share));
            }
        }
        Some(to)
    }

    pub(super) fn map_positions(&mut self, mut map: impl FnMut(Vec3) -> Vec3) {
        for (_, position) in &mut self.positions {
            *position = map(*position);
        }
    }

    pub(super) fn history(
        &self,
        from: eq_client_core::WorldPosition,
        to: eq_client_core::WorldPosition,
    ) -> Option<eq_client_core::movement::MovementPath> {
        if !self.has_positions() {
            return None;
        }
        let mut points: Vec<_> = self
            .positions
            .iter()
            .map(
                |&(seconds, position)| eq_client_core::movement::MovementPoint {
                    elapsed: std::time::Duration::from_secs_f32(seconds),
                    position: crate::world_position(position.to_array(), to.heading),
                },
            )
            .collect();
        points.first_mut()?.position = from;
        points.last_mut()?.position = to;
        eq_client_core::movement::MovementPath::new(points).ok()
    }
}

#[cfg(test)]
mod tests;
