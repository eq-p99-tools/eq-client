//! Build the engine-free frame from this character's accepted world state.
use super::Motion;
use eq_client_agent::AgentController;
use eq_client_core::{
    movement::{
        MovementOptions,
        keys::{ActSet, Keyboard},
    },
    outbox::Sender,
    world::ClientWorld,
};
use eq_client_movement::{
    Attack, InputReads, KeyFacts, Online, StepState, Viewing, driver::GuidanceFailure,
};
use std::time::{Duration, Instant};

// Repeated policy requests (even with idle frames between them) must not
// print a diagnostic on every movement frame. Each admission has its own clock.
fn guidance_warning(
    failure: Option<GuidanceFailure>,
    last: &mut Option<Instant>,
    now: Instant,
) -> Option<&'static str> {
    let message = match failure? {
        GuidanceFailure::UnsupportedHeight => {
            "cannot navigate because there is no supported floor at the requested camp or waypoint height. Check Z"
        }
    };
    if last.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(30)) {
        return None;
    }
    *last = Some(now);
    Some(message)
}

impl Motion {
    pub(in crate::host) fn advance(
        &mut self,
        world: &ClientWorld,
        sender: &dyn Sender,
        now: Instant,
        agent: &mut AgentController,
        slot: u32,
    ) {
        let prior = self.previous.replace(now).unwrap_or(now);
        let delta = now.saturating_duration_since(prior);
        let Some((floor, player)) = self.ground.as_ref().zip(world.player()) else {
            self.driver.clear();
            return;
        };
        if !world.in_world() || delta > Duration::from_millis(250) {
            self.driver.clear();
            return;
        }
        let mut inputs = InputReads {
            keys: KeyFacts {
                board: Keyboard::default(),
                scripted: ActSet::NONE,
                pressed: ActSet::NONE,
                taken: ActSet::NONE,
                focused: true,
                script_walk: false,
                script_routing: false,
                script_active: false,
                script_steers: false,
                script_orbit_keys: ActSet::NONE,
                scripted_facing: None,
                scripted_guidance: None,
                script_stride: eq_client_movement::RouteStride::default(),
                script_drop_policy: None,
            },
            delta: Some(delta),
            online: Online {
                world,
                regions: floor.regions(),
                enabled: true,
                server_placement: self.placements.last(world),
                placement_revision: self.placements.revision(),
            },
            collision: Some(&floor.collision),
            qol: &self.settings,
            auto_duck: false,
            auto_stand: false,
            movement: self.granted(world).then_some(MovementOptions::default()),
            lifts: None,
            attack: Some(Attack {
                requested: world.attack().requested_in(world.session_id()),
                intent: world.attack().intent(),
            }),
            question: false,
            spawned: Some((floor.body, floor.drawn)),
            viewing: Some(Viewing {
                yaw: eq_client_core::render_heading(player.position.heading) + std::f32::consts::PI,
                look: 0.,
                first_person: false,
                detached: false,
            }),
            client: floor.client,
            resources: None,
            look: None,
            aim: None,
            mounted: self.spells.mounted(world),
            levitating: eq_client_movement::levitation::active(
                floor.client,
                world,
                Some(&self.spells),
            ),
            rooted: false,
        };
        self.driver.step(
            agent,
            &mut inputs,
            &mut StepState {
                controls: &mut self.controls,
                follow_asked: &mut None,
                told_wait: &mut self.told_wait,
                input_trace: &mut self.trace,
            },
            sender,
            floor.mesh.clone(),
            now,
        );
        if let Some(message) =
            guidance_warning(self.driver.failure(), &mut self.last_guidance_warning, now)
        {
            eprintln!("slot {slot} {message}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_height_warnings_are_limited_per_slot_even_across_idle_frames() {
        let now = Instant::now();
        let failure = Some(GuidanceFailure::UnsupportedHeight);
        let mut first = None;
        let mut second = None;
        assert!(guidance_warning(None, &mut first, now).is_none());
        let warning = guidance_warning(failure, &mut first, now).unwrap();
        assert!(warning.contains("height"));
        assert_eq!(guidance_warning(failure, &mut second, now), Some(warning));
        assert!(guidance_warning(None, &mut first, now).is_none());
        assert!(guidance_warning(failure, &mut first, now + Duration::from_secs(29)).is_none());
        assert_eq!(
            guidance_warning(failure, &mut first, now + Duration::from_secs(30)),
            Some(warning)
        );
    }
}
