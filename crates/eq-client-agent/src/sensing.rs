//! Common navigation and position measurements for both agent hosts.
use eq_client_core::{
    FULL_TURN, SpawnKind, axes, movement::CollisionWorld, render_position, world::ClientWorld,
};
use glam::Vec3;
use std::time::Instant;

/// Last accepted position in this admission. Never infer velocity across relocations.
#[derive(Clone, Default)]
pub struct PositionHistory(Option<Position>);

impl PositionHistory {
    /// Sample a real world position. Two distinct timestamps are required.
    pub fn sample(
        &mut self,
        world: &ClientWorld,
        start: Instant,
        now: Instant,
    ) -> Option<[f32; 3]> {
        let player = world.player()?;
        let at = player.position;
        let point = Vec3::new(at.x, at.y, at.z);
        if !point.is_finite() || !(0.0..FULL_TURN).contains(&at.heading) {
            self.0 = None;
            return None;
        }
        let scope = Scope {
            start,
            admission: world.session_id()?,
            player: player.spawn_id,
            pad: world.last_local_pad().map(|p| p.revision),
            placement: world
                .last_same_zone_relocation()
                .map(|(revision, _)| revision),
        };
        measure(&mut self.0, scope, point, now)
    }
}
/// West is positive EQ X. Clockwise therefore decreases the EQ heading.
pub fn clearance(collision: &CollisionWorld, origin: Vec3, heading: f32) -> [f32; 8] {
    const LIMIT: f32 = 50.0;
    [0., 1., 2., 3., 4., 5., 6., 7.].map(|index| {
        let direction = axes::heading_direction(heading - index * (FULL_TURN / 8.0));
        collision
            .ray_distance(origin, axes::from_world(direction), LIMIT)
            .unwrap_or(LIMIT)
    })
}

/// Local line of sight to the confirmed, visible selection at this instant.
/// Return its identity alongside the measurement so observation assembly can
/// reject a stale ray. A clear segment does not establish a walkable route.
pub fn target_sight(
    world: &ClientWorld,
    collision: &CollisionWorld,
    now: Instant,
) -> Option<((u16, u64), bool)> {
    let id = world.target_intent()?.spawn_id?;
    spawn_sight(world, collision, now, id)
}

/// Check the same ray for a planned pull before changing the selection.
pub fn spawn_sight(
    world: &ClientWorld,
    collision: &CollisionWorld,
    now: Instant,
    id: u16,
) -> Option<((u16, u64), bool)> {
    let key = crate::receipts::visible(world, id)?;
    let target = world.spawn(id)?;
    if !matches!(
        world.displayed_spawn_kind(&target.state),
        SpawnKind::Npc | SpawnKind::Player
    ) || !world.interacts_with(&target.state)
    {
        return None;
    }
    // Match melee::target and approach_reason: use the carried target
    // position, and tolerate contacts in the final half unit of the ray.
    let from = Vec3::from_array(render_position(world.player()?.position));
    let to = Vec3::from_array(render_position(target.carried(world.generation(), now)));
    let offset = to - from;
    // At identical coordinates there is no ray. Leave sight unknown
    // without dropping the actor or reporting an obstruction.
    let direction = offset.try_normalize()?;
    let length = offset.length();
    let blocked = collision
        .ray_distance(from, direction, length)
        .is_some_and(|hit| hit < length - 0.5);
    Some((key, !blocked))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    start: Instant,
    admission: u64,
    player: u16,
    pad: Option<u64>,
    placement: Option<u64>,
}

#[derive(Clone, Copy)]
struct Position {
    scope: Scope,
    point: Vec3,
    at: Instant,
    velocity: Option<[f32; 3]>,
}

fn measure(
    previous: &mut Option<Position>,
    scope: Scope,
    point: Vec3,
    at: Instant,
) -> Option<[f32; 3]> {
    let velocity = previous.filter(|p| p.scope == scope).and_then(|p| {
        if p.at == at && p.point == point {
            return p.velocity;
        }
        let dt = at.checked_duration_since(p.at)?.as_secs_f32();
        if dt <= 0.0 {
            return None;
        }
        let measured = (point - p.point) / dt;
        measured.is_finite().then_some(measured.to_array())
    });
    *previous = Some(Position {
        scope,
        point,
        at,
        velocity,
    });
    velocity
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actors::tests::{admitted, npc};
    use eq_client_core::{
        WorldEvent, WorldUpdate,
        stamp::Admitted,
        targets::{TargetAnswer, TargetState},
        world::NoSpells,
    };
    use std::time::Duration;

    fn selected(now: Instant, id: u16, hidden: bool) -> ClientWorld {
        selected_at(now, id, hidden, -4.)
    }

    fn selected_at(now: Instant, id: u16, hidden: bool, x: f32) -> ClientWorld {
        let mut world = admitted();
        let mut actor = npc(42);
        actor.position.x = x;
        actor.invisible = hidden;
        for event in [
            WorldEvent::Spawns(vec![actor, npc(7)]),
            WorldEvent::TargetAnswer(Admitted {
                session_id: 1,
                event: TargetAnswer::Changed {
                    request_id: 0,
                    state: TargetState {
                        revision: 1,
                        spawn_id: Some(id),
                        available: true,
                    },
                },
            }),
        ] {
            world.apply(&WorldUpdate::Game(event), now, &NoSpells);
        }
        world
    }

    fn wall(east: f32) -> CollisionWorld {
        CollisionWorld::new([
            [[-5., -5., east], [5., -5., east], [5., 5., east]],
            [[-5., -5., east], [5., 5., east], [-5., 5., east]],
        ])
        .unwrap()
    }

    #[test]
    fn target_sight_uses_the_melee_endpoint_margin_and_actor_revision() {
        let now = Instant::now();
        let mut world = selected(now, 42, false);
        world.apply(
            &WorldUpdate::Game(WorldEvent::HealthPercent {
                spawn_id: 42,
                percent: 0,
            }),
            now,
            &NoSpells,
        );
        let key = (42, world.spawn(42).unwrap().revision);
        // Synthetic actor is four units east. The final half unit is tolerated.
        for (east, clear) in [(3.4, false), (3.5, true), (5., true)] {
            assert_eq!(target_sight(&world, &wall(east), now), Some((key, clear)));
        }
    }

    #[test]
    fn coincident_target_has_no_ray_to_test() {
        let now = Instant::now();
        let world = selected_at(now, 42, false, 0.);
        assert_eq!(world.target_intent().unwrap().spawn_id, Some(42));
        assert_eq!(target_sight(&world, &wall(3.), now), None);
    }
    #[test]
    fn target_sight_is_unknown_for_self_hidden_missing_or_stale_selection() {
        let now = Instant::now();
        let collision = wall(2.);
        for (id, hidden) in [(7, false), (42, true), (43, false)] {
            let world = selected(now, id, hidden);
            assert_eq!(target_sight(&world, &collision, now), None);
        }
        let mut world = selected(now, 42, false);
        world.apply(
            &WorldUpdate::Game(WorldEvent::Spawns(vec![npc(42)])),
            now,
            &NoSpells,
        );
        assert_eq!(target_sight(&world, &collision, now), None);
    }

    #[test]
    fn rays_turn_clockwise_to_the_right_of_the_current_heading() {
        // In render space north is +X, east is +Z.
        let mesh = CollisionWorld::new([
            [[5., -10., -40.], [5., -10., 40.], [5., 10., 40.]],
            [[5., -10., -40.], [5., 10., 40.], [5., 10., -40.]],
            [[-40., -10., 7.], [40., -10., 7.], [40., 10., 7.]],
            [[-40., -10., 7.], [40., 10., 7.], [-40., 10., 7.]],
        ])
        .unwrap();
        let north = clearance(&mesh, Vec3::ZERO, 0.0);
        let west = clearance(&mesh, Vec3::ZERO, FULL_TURN / 4.0);
        let diagonal = std::f32::consts::SQRT_2;
        let expected = [
            5.,
            5. * diagonal,
            7.,
            7. * diagonal,
            50.,
            50.,
            50.,
            5. * diagonal,
        ];
        for (index, distance) in expected.into_iter().enumerate() {
            assert!((north[index] - distance).abs() < 1e-4);
            assert!((west[(index + 2) % 8] - distance).abs() < 1e-4);
        }
    }

    #[test]
    fn accepted_velocity_is_in_eq_axes_and_duplicate_reads_do_not_stop_it() {
        let start = Instant::now();
        let scope = Scope {
            start,
            admission: 2,
            player: 3,
            pad: None,
            placement: None,
        };
        let mut prior = None;
        let at = start + Duration::from_millis(250);
        let p = Vec3::new(-2., 1., 4.);
        assert!(measure(&mut prior, scope, Vec3::ZERO, start).is_none());
        for _ in 0..2 {
            let v = measure(&mut prior, scope, p, at).unwrap();
            assert!(Vec3::from_array(v).abs_diff_eq(Vec3::new(-8., 4., 16.), f32::EPSILON));
        }
        for changed in [
            Scope {
                admission: 4,
                ..scope
            },
            Scope {
                pad: Some(4),
                ..scope
            },
            Scope {
                placement: Some(9),
                ..scope
            },
            Scope { start: at, ..scope },
        ] {
            let mut track = prior;
            assert!(measure(&mut track, changed, p, at + Duration::from_secs(1)).is_none());
        }
        assert!(measure(&mut prior, scope, Vec3::ZERO, at).is_none());
    }
}
