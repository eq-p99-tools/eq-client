//! Direct pursuit stays direct on supported ground. Only an unsafe direct
//! path invokes the same route planner used by ordinary scripted walking.
use super::{Duration, Following, Script, Step, Vec3, debug, spawn_goal, walking};
use crate::{PlayerBody, online::OnlineState};
use eq_client_assets::ui::InstalledClient;
use eq_client_core::movement::AirborneController;
pub(super) use eq_client_movement::pursuit::Edges;
use eq_client_movement::pursuit::{Ground, Leg, pinned};

#[allow(
    clippy::too_many_arguments,
    reason = "one direct-versus-routed chase transition with its observed inputs"
)]
pub(super) fn aim(
    script: &mut Script,
    online: &OnlineState,
    client: InstalledClient,
    body: PlayerBody,
    collision: &eq_client_core::movement::CollisionWorld,
    mesh: Option<&crate::zone_navmesh::ZoneNavMesh>,
    airborne: Option<&AirborneController>,
    carried: eq_client_core::WorldPosition,
    range: f32,
    now: Duration,
) -> Result<Option<eq_client_core::WorldPosition>, String> {
    let world = online.world();
    let id = script.awaited.ok_or("chase needs its original target")?;
    let actor = pinned(world, id, script.chase_actor)?;
    let target = &actor.state;
    let ground = Ground::new(world, client, body, collision, airborne, script.allow_drops)
        .ok_or("chase needs a current player")?;
    let collision = &ground.collision;
    let feet = ground.feet;
    let goal = spawn_goal(
        Some(collision),
        Vec3::from_array(eq_client_core::render_position(carried)),
        crate::entities::Drawn::of(client, world, (target.race, target.gender, target.size)),
    );
    if ground.reached(goal, range) {
        script.route = None;
        return Ok(None);
    }
    if script.route.is_none() && !script.chase_needs_route {
        match ground.direct(goal, range) {
            Ok(()) => return Ok(Some(carried)),
            Err(reason) => script.chase_route_reason = Some(reason),
        }
    }
    if script.route.is_none() && script.walk_scope.is_none() {
        script
            .progress
            .event("Chase finding a safe route around a drop".to_owned());
        debug!(id, ?feet, ?goal, ?carried, raw_target = ?actor.reported_position(),
            target_model = ?(target.race, target.gender, target.size),
            allow_damaging_drops = script.allow_drops,
            "Script chase direct path needs a safe route");
    }
    if !walking::prepare(
        script,
        &Step::Chase(range, Duration::ZERO),
        online,
        client,
        body,
        collision,
        mesh,
        // A chase takes no lift.
        None,
        ground.falls(script.chase_edges),
        // Nor does it jump or swim.
        None,
        None,
        range,
    )? {
        return Ok(None);
    }
    let route = script.route.as_mut().expect("prepared above");
    match ground.next(route, goal, script.chase_edges, now)? {
        Leg::Searching => Ok(None),
        Leg::RetryWithDrops => {
            script.chase_edges = Edges::WithDrops;
            script.chase_needs_route = true;
            script.route = None;
            script.following = None;
            Ok(None)
        }
        Leg::Toward(toward) => {
            if script.following.is_none_or(|last| last.toward != toward) {
                debug!(?feet, ?toward, ?goal, index = route.waypoints_reached(),
                    polygons = ?mesh.and_then(|meshes| meshes.for_zone_walker(world.zone(), meshes.walker_size(body, client)).ok())
                        .map(|mesh| (mesh.locate(feet), mesh.locate(toward), mesh.locate(goal))),
                    "Script chase following safe route");
            }
            script.following = Some(Following {
                toward,
                index: route.waypoints_reached(),
                ahead: route.remaining(),
                left: route.distance_left(feet, goal),
                traced: Some(now),
            });
            Ok(Some(eq_client_core::world_position(
                (toward + Vec3::Y * body.feet_offset).to_array(),
                0.0,
            )))
        }
        Leg::Blocked(_) => {
            script.route = None;
            Err(no_route(script))
        }
    }
}

fn no_route(script: &Script) -> String {
    format!(
        "{}; no safe route to the chase target",
        script
            .chase_route_reason
            .unwrap_or("chase has no verified safe path")
    )
}

#[cfg(test)]
mod tests;
