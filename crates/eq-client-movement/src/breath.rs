//! The admitted player's air counter and checked liquid reports, with no engine.
use crate::{LiquidBasis, attributes::SpellNames};
use eq_client_assets::regions::{Medium, ZoneRegions};
use eq_client_core::{
    Capability, ClientCommand, PlayerState,
    breath::{Air, Breath, Sample, titanium_capacity, water_breathing_race},
    hazards::{HazardCommand, LiquidHazard, LiquidObservation},
    outbox::Sender,
    qol::Fix,
    world::ClientWorld,
};
use std::time::Instant;

mod modifiers;
pub use modifiers::race;

#[cfg(feature = "testing")]
/// Inputs inspected by the renderer's inventory and spell fixtures.
pub mod testing {
    pub use super::modifiers::{Need, read};
}

pub mod head;

/// Why the current frame could not supply an air observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// No admitted character.
    OutsideAdmission,
    /// The Gills for Days option skips the air counter.
    Gills,
    /// The admitted character is not in the world now.
    OutOfWorld,
    /// A move waits for the server.
    MovementPending,
    /// The server has not confirmed a move.
    MovementUnconfirmed,
    /// The zone scene is still loading.
    SceneLoading,
    /// No head basis for the drawn model.
    MissingHeadBasis,
    /// The drawn model changed since the basis was read.
    ModelChanged,
    /// The basis belongs to another model.
    ModelMismatch,
    /// The zone header has not said its model scale.
    MissingZoneScale,
    /// The head offset is not a usable number.
    InvalidHeadOffset,
    /// Whether the head is in air or water is unknown.
    UnresolvedMedium,
    /// The server sent no Titanium environment profile for the player.
    MissingProfile,
    /// Alternate advancement effects on air cannot be read.
    AlternateAdvancement,
    /// The equipped modifiers cannot be read.
    Equipment,
    /// The food environment cannot be read.
    Food,
    /// The buff slots are unknown.
    BuffSlots,
    /// A buff's effects on air cannot be read.
    Effects,
    /// An air modifier has no settled buff slot.
    UnslottedModifier,
    /// No breath capacity for these inputs.
    Capacity,
}

impl Unavailable {
    /// A short name for the gap log.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::OutsideAdmission => "outside admission",
            Self::Gills => "gills",
            Self::OutOfWorld => "out of world",
            Self::MovementPending => "movement pending",
            Self::MovementUnconfirmed => "movement unconfirmed",
            Self::SceneLoading => "scene loading",
            Self::MissingHeadBasis => "missing head basis",
            Self::ModelChanged => "model changed",
            Self::ModelMismatch => "model mismatch",
            Self::MissingZoneScale => "missing zone scale",
            Self::InvalidHeadOffset => "invalid head offset",
            Self::UnresolvedMedium => "unresolved medium",
            Self::MissingProfile => "missing profile",
            Self::AlternateAdvancement => "alternate advancement",
            Self::Equipment => "equipment",
            Self::Food => "food",
            Self::BuffSlots => "buff slots",
            Self::Effects => "effects",
            Self::UnslottedModifier => "unslotted modifier",
            Self::Capacity => "capacity",
        }
    }
}

/// Head medium and counter input for diagnostics.
pub type Probe = (Option<Medium>, Result<Sample, Unavailable>);
/// Head sample and any verified maximum HP.
pub type Observation = (Option<Medium>, Result<(Sample, Option<u32>), Unavailable>);

/// Air clock and last observation for one local player.
#[derive(Default)]
pub struct AirState {
    admission: Option<(u64, u16)>,
    placement: u64,
    breath: Breath,
    probe: Option<Probe>,
    /// The world's drowning records count as last seen
    /// ([`eq_client_core::world::ClientWorld::drowning_records`]).
    drowning_records: Option<u32>,
}

/// Slower of the two granted horizontal stroke speeds, for both walking
/// scripts and agent routes.
#[must_use]
pub fn swim_speed(controls: &crate::Controls) -> Option<f32> {
    use eq_client_core::movement::water::WetCaps;
    let swim = controls.granted.swim?;
    let speed = [swim.set, swim.slower]
        .map(|set| WetCaps::new(set, swim.forward, 0.).horizontal)
        .into_iter()
        .fold(f32::MAX, f32::min);
    (speed.is_finite() && speed > 0.).then_some(speed)
}

impl AirState {
    /// The air meter, when the head is known to be submerged.
    #[must_use]
    pub const fn air(&self) -> Option<Air> {
        self.breath.air()
    }

    /// Distance an agent can plan to swim under water. Reserve half the
    /// remaining air for turns and delays. On land the current sample only
    /// says the head is in air, so check the actual underwater effects too.
    pub fn swim_distance(
        &self,
        world: &ClientWorld,
        spells: &impl SpellNames,
        controls: &crate::Controls,
        placement: u64,
    ) -> Option<f32> {
        let speed = swim_speed(controls)?;
        let player = world.player()?;
        if !world.can(Capability::Swimming)
            || self.admission != Some((world.session_id()?, player.spawn_id))
            || self.placement != placement
            || self.drowning_records != Some(world.drowning_records())
            || !matches!(
                self.probe?,
                (
                    _,
                    Ok(Sample::CanBreathe | Sample::Submerged(_))
                        | Err(Unavailable::MovementPending)
                )
            )
        {
            return None;
        }
        match submerged(world, spells, player).ok()?.0 {
            Sample::CanBreathe => Some(f32::MAX),
            Sample::Submerged(capacity) => {
                let left = u16::try_from(self.breath.available(capacity)).unwrap_or(u16::MAX);
                // A known empty supply still permits a surface-only route.
                Some(f32::from(left) * speed * 0.5)
            }
            Sample::Unknown => None,
        }
    }

    /// The latest observation or reason it could not be made.
    #[must_use]
    pub const fn probe(&self) -> Option<Probe> {
        self.probe
    }

    /// Runs only in an eligible admission. Reporting policy gates damage
    /// amounts independently of the air counter.
    pub fn advance(
        &mut self,
        now: Instant,
        world: &ClientWorld,
        qol: &eq_client_core::qol::Settings,
        placement: u64,
        movement: LiquidBasis,
        sample: impl FnOnce(&PlayerState) -> Observation,
    ) -> Option<u32> {
        let scope = world.session_id().zip(world.player()).filter(|_| {
            !world.ended()
                && !world.is_dead()
                && crate::generations::dialect(world.generation()).breath_read
        });
        // Skipping the counter withholds the drowning reports every Titanium
        // session takes, so the departure gate applies as it does elsewhere.
        let gills = qol.on(Fix::GillsForDays) && world.can(Capability::GameplayDepartures);
        let Some((admission, player)) = scope.filter(|_| !gills) else {
            *self = Self {
                probe: Some((
                    None,
                    Err(if scope.is_some() {
                        Unavailable::Gills
                    } else {
                        Unavailable::OutsideAdmission
                    }),
                )),
                ..Self::default()
            };
            return None;
        };
        if !world.in_world() {
            self.breath.interrupt();
            self.probe = Some((None, Err(Unavailable::OutOfWorld)));
            return None;
        }
        let can_report = !qol.on(Fix::IgnoreEnvironmentalDamage) && world.can(Capability::Drowning);
        let scope = (admission, player.spawn_id);
        if movement == LiquidBasis::Unconfirmed {
            self.set_scope(scope, placement);
            self.breath.hide_air();
            self.probe = Some((None, Err(Unavailable::MovementUnconfirmed)));
            return None;
        }
        if movement == LiquidBasis::Pending {
            // The worker may already have moved while its result is in flight.
            // Keep the tick due so it can use the next observed position.
            self.set_scope(scope, placement);
            self.probe = Some((None, Err(Unavailable::MovementPending)));
            return None;
        }
        self.set_scope(scope, placement);
        let records = world.drowning_records();
        if self
            .drowning_records
            .replace(records)
            .is_some_and(|seen| seen != records)
        {
            // A drowning record the server sent empties the counter while
            // the head is under, as the program's does (read R49-3b).
            self.breath.empty();
        }
        let (medium, result) = sample(player);
        let (sample, maximum) = result.unwrap_or((Sample::Unknown, None));
        let amount = self
            .breath
            .sample(now, sample, maximum.filter(|_| can_report));
        self.probe = Some((medium, result.map(|(sample, _)| sample)));
        amount
    }

    #[cfg(feature = "testing")]
    /// Seed the air counter for renderer fixtures.
    pub fn observe(
        &mut self,
        now: Instant,
        admission: (u64, u16),
        placement: u64,
        sample: Sample,
        maximum_hp: Option<u32>,
    ) -> Option<u32> {
        self.set_scope(admission, placement);
        self.breath.sample(now, sample, maximum_hp)
    }

    fn set_scope(&mut self, admission: (u64, u16), placement: u64) {
        if self.admission != Some(admission) {
            *self = Self {
                admission: Some(admission),
                placement,
                ..Self::default()
            };
        } else if self.placement != placement {
            self.placement = placement;
            self.breath.interrupt();
        }
    }
}

fn head_medium(
    world: &ClientWorld,
    regions: Option<&ZoneRegions>,
    basis: Option<head::Basis>,
    player: &PlayerState,
) -> Result<Medium, Unavailable> {
    let regions = regions.ok_or(Unavailable::SceneLoading)?;
    let basis = basis.ok_or(Unavailable::MissingHeadBasis)?;
    let mut head = eq_client_core::render_position(player.position);
    head[1] += basis.for_player(world, player)?;
    regions.medium_at(head).ok_or(Unavailable::UnresolvedMedium)
}

/// Sample the player's head at the committed position, never the camera.
pub fn observe_head(
    world: &ClientWorld,
    regions: Option<&ZoneRegions>,
    basis: Option<head::Basis>,
    spells: &impl SpellNames,
    player: &PlayerState,
) -> Observation {
    let medium = match head_medium(world, regions, basis, player) {
        Ok(medium) => medium,
        Err(reason) => return (None, Err(reason)),
    };
    // In a zone with no breathable air a head out of water doesn't breathe
    // either: only a water-breathing race or effect 14 does (0x41a753 /
    // 0x5f6c40, zone flag 0x4000; read R41 d).
    let airless = world
        .generation()
        .water()
        .zip(world.zone_number())
        .is_some_and(|(water, zone)| water.airless(zone));
    let sample = match medium {
        Medium::Air if !airless => Ok((Sample::CanBreathe, None)),
        Medium::Air | Medium::Water | Medium::Lava | Medium::OtherSubmerging => {
            submerged(world, spells, player)
        }
    };
    (Some(medium), sample)
}

/// Only resolved inventory, spell and HP inputs can produce damage.
///
/// # Errors
/// Returns the unresolved modifier or capacity.
pub fn submerged(
    world: &ClientWorld,
    spells: &impl SpellNames,
    player: &PlayerState,
) -> Result<(Sample, Option<u32>), Unavailable> {
    let race = modifiers::race(world, player);
    if water_breathing_race(race) {
        return Ok((Sample::CanBreathe, None));
    }
    if world.can(Capability::Drowning)
        && modifiers::read(world, spells, player, modifiers::Need::Breathing)?.water_breathing
    {
        return Ok((Sample::CanBreathe, None));
    }
    let inputs = modifiers::read(world, spells, player, modifiers::Need::Air)?;
    if inputs.water_breathing {
        return Ok((Sample::CanBreathe, None));
    }
    let capacity = titanium_capacity(race, inputs.stamina, inputs.breath_level)
        .ok_or(Unavailable::Capacity)?;
    let maximum_hp = if inputs.invulnerable {
        None
    } else {
        inputs.maximum_hp(world)
    };
    Ok((Sample::Submerged(capacity), maximum_hp))
}

/// Post a single report for the same accepted position and worker revision.
pub fn report(
    sender: &dyn Sender,
    world: &ClientWorld,
    now: Instant,
    hazard: LiquidHazard,
    amount: u32,
) {
    let Some((revision, player)) = world.liquid_hazard_revision().zip(world.player()) else {
        return;
    };
    let _ = sender.post(world, |stamp| {
        ClientCommand::Hazard(stamp.on(HazardCommand::Liquid {
            hazard,
            amount,
            observation: LiquidObservation {
                revision,
                position: player.position,
                sampled_at: now,
            },
        }))
    });
}
