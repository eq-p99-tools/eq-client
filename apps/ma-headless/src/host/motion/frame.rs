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
use eq_client_movement::{Attack, InputReads, KeyFacts, Online, StepState, Viewing};
use std::time::Instant;

impl Motion {
    pub(in crate::host) fn swim_distance(
        &self,
        world: &ClientWorld,
        air: &eq_client_movement::breath::AirState,
    ) -> Option<f32> {
        air.swim_distance(
            world,
            &self.spells,
            &self.controls,
            self.placements.revision(),
        )
    }

    pub(in crate::host) fn advance(
        &mut self,
        world: &ClientWorld,
        sender: &dyn Sender,
        now: Instant,
        agent: &mut AgentController,
        slot: u32,
        air: &eq_client_movement::breath::AirState,
    ) {
        if self.swim_stop.is_some() && self.controls.waiting() {
            return;
        }
        let prior = self.previous.replace(now).unwrap_or(now);
        let delta = now.saturating_duration_since(prior);
        let Some((floor, player)) = self.ground.as_ref().zip(world.player()) else {
            self.driver.clear();
            return;
        };
        if !world.in_world() {
            self.driver.clear();
            return;
        }
        let mut inputs = InputReads {
            swim_distance: self.swim_distance(world, air),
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
        if std::mem::take(&mut self.surface) {
            aim_up(&mut inputs);
            self.controls.set_steering(1., 0.);
        }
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
        // Ground frames wait for the last ordinary step to finish playing.
        // Advance that clock as the renderer does, but keep the worker's
        // accepted position as the only input to the next observation.
        // Consume a pending return to the accepted place too, or a stun,
        // changed speed or refused step keeps the next ground frame waiting.
        let mut drawn = floor.drawn;
        self.controls.restore_observed_preview(world);
        self.controls.prepare_translation_restore(world);
        self.controls.apply_translation_restore(&mut drawn);
        self.controls
            .advance_display(delta.as_secs_f32(), &mut drawn);
        if let Some(message) = self.driver.warning(now) {
            eprintln!("slot {slot} {message}");
        }
    }
}

fn aim_up(inputs: &mut InputReads<'_>) {
    inputs.keys.script_active = true;
    inputs.keys.script_steers = true;
    inputs
        .keys
        .scripted
        .insert(eq_client_core::movement::keys::Act::Forward);
    if let Some(view) = &mut inputs.viewing {
        view.look = std::f32::consts::FRAC_PI_2;
    }
}
