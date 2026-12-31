//! Changes shared by the character and the zone entry for the same actor.
use super::{ClientWorld, MotionReport, PlayerState, Spawn, SpawnSource, zone::still_if_corpse};
use crate::{
    WorldPosition,
    outfit::{Features, TextureSlot, WearChange},
    vision::Invisibility,
};
use eq_network_game::appearance::AppearanceChange;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) enum ActorUpdate<'a> {
    Admitted(&'a PlayerState),
    Appeared,
    Motion((WorldPosition, [f32; 3], f32), Instant),
    Sent(WorldPosition, Instant),
    Visibility(Invisibility),
    Appearance(&'a AppearanceChange),
    Features(Features),
    Wear(&'a WearChange),
}

impl ClientWorld {
    /// A character can be admitted without a corresponding zone entry.
    /// After admission, update only the records that actually exist.
    pub(super) fn update_actor(&mut self, id: u16, change: ActorUpdate<'_>) {
        let player = self.player.as_mut().filter(|p| p.spawn_id == id);
        let spawn = self.zone.spawns.get_mut(&id);
        match change {
            ActorUpdate::Admitted(character) => {
                // Admission resets the whole zone before installing the player.
                debug_assert!(spawn.is_none());
                self.player = Some(character.clone());
            }
            ActorUpdate::Appeared => {
                if let (Some(player), Some(spawn)) = (player, spawn)
                    && !spawn.is_corpse()
                {
                    spawn.join_player(player, self.zone.player_form);
                }
            }
            ActorUpdate::Motion(motion, now) => {
                if let Some(player) = player {
                    player.position = motion.0;
                }
                if let Some(spawn) = spawn {
                    spawn.moved(motion, now);
                }
            }
            ActorUpdate::Sent(position, created) => {
                if let Some(player) = player {
                    player.position = position;
                }
                // The receipt gives a position but no new velocity or input.
                // A late receipt cannot drag an already placed corpse.
                if let Some(spawn) = spawn.filter(|s| !s.is_corpse() && !s.corpse_position) {
                    let motion = (position, spawn.state.velocity, spawn.state.forward);
                    spawn.moved(motion, created);
                }
            }
            ActorUpdate::Visibility(state) => {
                if let Some(spawn) = spawn {
                    state.apply(&mut spawn.state);
                }
                if let Some(player) = player {
                    player.appearance.titanium_invisibility = match state {
                        Invisibility::Titanium(value) => Some(value),
                        Invisibility::EqMac(_) => None,
                    };
                }
            }
            ActorUpdate::Appearance(change) => self.apply_appearance(id, change),
            ActorUpdate::Features(features) => {
                if let Some(player) = player {
                    player.appearance.set_features(features);
                }
                if let Some(spawn) = spawn {
                    spawn.state.appearance.set_features(features);
                }
            }
            ActorUpdate::Wear(change) => {
                if let Some(player) = player {
                    player.appearance.apply(change);
                }
                if let Some(spawn) = spawn {
                    spawn.state.appearance.apply(change);
                    // Even a repeated head item rebuilds the head after Show My Helm.
                    if change.slot == TextureSlot::Head {
                        spawn.build_head();
                    }
                }
            }
        }
    }

    fn apply_appearance(&mut self, id: u16, change: &AppearanceChange) {
        // The Titanium illusion record leaves the actor's current gender intact at 0xff.
        let keep_gender = crate::generations::dialect(self.generation()).illusion_keeps_gender
            && (matches!(change, AppearanceChange::Illusion(look) if look.gender == u8::MAX));
        if let Some(spawn) = self.zone.spawns.get_mut(&id) {
            let gender = spawn.state.gender;
            spawn.state.apply_appearance(change);
            if keep_gender {
                spawn.state.gender = gender;
            }
            if matches!(change, AppearanceChange::Illusion(_)) {
                spawn.build_head();
            }
        }
        let Some(player) = self.player.as_mut().filter(|p| p.spawn_id == id) else {
            return;
        };
        player.appearance.apply_update(change);
        let old = self
            .zone
            .player_form
            .unwrap_or((player.race, player.gender, player.size));
        let form = match change {
            AppearanceChange::Size(size) => (old.0, old.1, *size),
            AppearanceChange::Illusion(look) => (
                look.race,
                if keep_gender {
                    old.1
                } else {
                    u32::from(look.gender)
                },
                look.size,
            ),
            _ => return,
        };
        self.liquid_hazards.own_model_changed |= form != old;
        self.zone.player_form = Some(form);
    }
}

impl Spawn {
    fn moved(
        &mut self,
        (position, velocity, forward): (WorldPosition, [f32; 3], f32),
        now: Instant,
    ) {
        self.state.position = position;
        self.state.velocity = velocity;
        self.state.forward = forward;
        still_if_corpse(&mut self.state);
        self.corpse_position = false;
        self.motion_report = MotionReport::new(&self.state, now);
        self.carry_cache = None;
    }

    /// Whether the received and current models both agree with the
    /// character's head reference. Joining the copies can mask a mismatch.
    #[must_use]
    pub fn matches_player_model(&self, player: &PlayerState) -> bool {
        let model = &self.state;
        !matches!(
            self.source,
            SpawnSource::LocalPlayer {
                model_mismatch: true
            }
        ) && (model.race, model.gender, model.size.to_bits())
            == (player.race, player.gender, player.size.to_bits())
    }

    // A late or replacement record must not rewind the player's movement
    // or discard updates received since admission. Keep its own velocity.
    fn join_player(&mut self, player: &PlayerState, form: Option<(u32, u32, f32)>) {
        self.source = SpawnSource::LocalPlayer {
            model_mismatch: !self.matches_player_model(player),
        };
        self.state.position = player.position;
        self.motion_report.position = player.position;
        self.state.walk_speed = player.walk_speed;
        self.state.run_speed = player.run_speed;
        (self.state.race, self.state.gender, self.state.size) =
            form.unwrap_or((player.race, player.gender, player.size));
        self.state.appearance = player.appearance;
        if let Some(value) = player.appearance.titanium_invisibility {
            self.state.invisible = value != 0;
        }
        self.build_head();
    }

    #[cfg(debug_assertions)]
    pub(super) fn check_player(&self, player: &PlayerState, form: Option<(u32, u32, f32)>) {
        if self.is_corpse() {
            return;
        }
        debug_assert!(matches!(self.source, SpawnSource::LocalPlayer { .. }));
        let state = &self.state;
        let report = self.motion_report;
        if !self.corpse_position {
            debug_assert_eq!(state.position, player.position, "own position");
        }
        debug_assert_eq!(state.position, report.position, "own motion origin");
        debug_assert_eq!(state.velocity, report.velocity, "own velocity");
        debug_assert_eq!(
            state.forward.to_bits(),
            report.forward.to_bits(),
            "own input"
        );
        debug_assert_eq!(
            (state.walk_speed, state.run_speed),
            (player.walk_speed, player.run_speed),
            "own speeds"
        );
        debug_assert_eq!(
            (state.race, state.gender, state.size),
            form.unwrap_or((player.race, player.gender, player.size)),
            "own form"
        );
        debug_assert_eq!(
            state.appearance, player.appearance,
            "own appearance and wear"
        );
    }
}
