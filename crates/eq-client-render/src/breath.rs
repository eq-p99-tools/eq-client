//! Samples local air from the player's head, independently of camera and HP.
#[cfg(test)]
mod aa_tests;
pub(super) use eq_client_world::breath::head;
mod lava;
#[cfg(test)]
mod modifiers;
#[cfg(test)]
mod motion_tests;
pub(crate) mod resists;

#[cfg(test)]
use eq_client_assets::regions::Medium;
#[cfg(test)]
use eq_client_core::{Capability, ClientCommand, qol::Fix};
#[cfg(test)]
use eq_client_movement::LiquidBasis;
pub(crate) use eq_client_movement::breath::race as shown_race;
use eq_client_movement::breath::{self, AirState, Observation, Probe, submerged};
#[cfg(test)]
use std::time::Instant;

use crate::{
    Player,
    online::OnlineState,
    options::OptionsState,
    outbox::Outbox,
    spellbook::SpellNames,
    windows::{Shown, WindowId},
};
use bevy::prelude::*;
use eq_client_core::{
    PlayerState,
    breath::{Air, Sample},
    hazards::LiquidHazard,
};

/// Admission-scoped adapter around the typed air counter.
#[derive(Resource, Default)]
pub(super) struct State {
    pub(super) air: AirState,
    heat: lava::Heat,
}

pub(super) use eq_client_world::breath::Unavailable;

impl State {
    pub(super) const fn air(&self) -> Option<Air> {
        self.air.air()
    }

    pub(super) const fn probe(&self) -> Option<Probe> {
        self.air.probe()
    }
}

fn observe_head(
    online: &OnlineState,
    basis: Option<head::Basis>,
    spells: &SpellNames,
    player: &PlayerState,
) -> Observation {
    breath::observe_head(
        online.world(),
        (!online.scene_loading()).then_some(&online.regions),
        basis,
        spells,
        player,
    )
}

pub(super) fn update(
    (online, motion, real): (
        Res<OnlineState>,
        Res<crate::motion::Controls>,
        crate::real_clock::RealClock,
    ),
    options: Res<OptionsState>,
    spells: Res<SpellNames>,
    body: Query<&head::Basis, With<Player>>,
    outbox: ResMut<Outbox>,
    mut state: ResMut<State>,
    mut shown: ResMut<Shown>,
) {
    let world = online.world();
    let now = real.now();
    let qol = &options.options.qol;
    let movement = motion.liquid_basis(world.session_id(), now);
    if let Some(amount) = state.air.advance(
        now,
        world,
        qol,
        online.placement_revision(),
        movement,
        |player| observe_head(&online, body.single().ok().copied(), &spells, player),
    ) {
        breath::report(&*outbox, world, now, LiquidHazard::Drowning, amount);
    }
    if let Some((hazard, amount)) = state.heat.advance(now, &online, qol, &spells, movement) {
        breath::report(&*outbox, world, now, hazard, amount);
    }
    match (state.air().is_some(), shown.is_open(WindowId::Breath)) {
        (true, false) => shown.open(WindowId::Breath),
        (false, true) => shown.close(WindowId::Breath),
        _ => (),
    }
}

/// How many seconds a full breath lasts the player under water; None for one
/// who breathes there. What is not known counts as the shortest any has.
pub(super) fn seconds(
    world: &eq_client_core::world::ClientWorld,
    spells: &SpellNames,
) -> Option<f32> {
    const SHORTEST: u16 = 10;
    let sample = world
        .player()
        .and_then(|player| submerged(world, spells, player).ok());
    match sample {
        Some((Sample::CanBreathe, _)) => None,
        Some((Sample::Submerged(ticks), _)) => {
            Some(f32::from(u16::try_from(ticks.get()).unwrap_or(u16::MAX)))
        }
        Some((Sample::Unknown, _)) | None => Some(f32::from(SHORTEST)),
    }
}

/// A small meter for skins without a usable `BreathWindow`.
#[derive(Component)]
pub(super) struct Fallback;

pub(super) fn fallback(
    mut commands: Commands,
    state: Res<State>,
    native: Query<(), With<crate::skinned::NativeGauge>>,
    panel: Query<Entity, With<Fallback>>,
) {
    let visible = state.air().is_some() && native.is_empty();
    let mut panels = panel.iter();
    if visible && panels.next().is_none() {
        commands
            .spawn((
                Node {
                    position_type: PositionType::Absolute,
                    top: px(70),
                    left: px(0),
                    right: px(0),
                    justify_content: JustifyContent::Center,
                    ..default()
                },
                GlobalZIndex(12),
                Fallback,
            ))
            .with_children(|root| {
                root.spawn((
                    Node {
                        width: px(160),
                        padding: UiRect::all(px(4)),
                        flex_direction: FlexDirection::Column,
                        row_gap: px(4),
                        ..default()
                    },
                    crate::theme::surface(),
                ))
                .with_children(|panel| {
                    panel.spawn((
                        Text::new("Air Remaining"),
                        crate::theme::font(crate::theme::Size::Label),
                        TextColor(crate::theme::INK),
                    ));
                    panel
                        .spawn((
                            Node {
                                height: px(6),
                                width: percent(100),
                                ..default()
                            },
                            BackgroundColor(crate::theme::WELL),
                        ))
                        .with_child((
                            Node {
                                height: percent(100),
                                width: percent(0),
                                ..default()
                            },
                            BackgroundColor(crate::theme::CAST),
                            crate::skinned::Shows::Fill(8),
                        ));
                });
            });
    }
    // Keep the first existing fallback when it is needed, and remove the
    // rest even if a previous frame somehow supplied more than one.
    for panel in panels {
        commands.entity(panel).despawn();
    }
}

#[cfg(test)]
mod tests;
