//! Redraws a visible model without treating its changed look as a new spawn.
use super::{NearbyEntities, Stores, character};
use crate::{Player, PlayerBody, names::Overhead};
use bevy::prelude::*;
use eq_client_assets::ui::InstalledClient;
use eq_client_core::{
    SpawnKind,
    player_models::LuclinModels,
    world::{ClientWorld, Spawn},
};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DrawnSpawn(u64, u32, u32, u32);

impl DrawnSpawn {
    pub(super) fn of(spawn: &Spawn) -> Self {
        let s = &spawn.state;
        Self(spawn.revision, s.race, s.gender, s.size.to_bits())
    }
}

/// The last requested form whose model was placed on the local movement root.
#[derive(Component)]
pub(crate) struct OwnLook(u32, u32, f32);

type Body<'a> = (
    Entity,
    &'a PlayerBody,
    Option<&'a OwnLook>,
    Option<&'a character::AnimatedCharacter>,
    Option<&'a character::Model>,
);
pub(crate) type OwnBody<'w, 's> = Query<'w, 's, Body<'static>, With<Player>>;

pub(super) fn refresh(
    commands: &mut Commands,
    world: &ClientWorld,
    (entity, body, seen, drawn, current): Body,
    (nearby, directory, luclin): (&mut NearbyEntities, &Path, LuclinModels),
    client: InstalledClient,
    (meshes, materials): Stores,
) {
    let Some(player) = world.player() else { return };
    let Some(form @ (race, gender, size)) = world.player_form() else {
        return;
    };
    // Admission already installed this model on this particular root.
    let before = seen.map_or((player.race, player.gender, player.size), |s| {
        (s.0, s.1, s.2)
    });
    if form == before {
        return;
    }
    let resolved = if (before.0, before.1) == (race, gender) && current.is_some() {
        Some((current.map(|m| m.0.clone()), race))
    } else {
        nearby
            .resolve(
                world,
                directory,
                (race, gender, SpawnKind::Player),
                luclin,
                false,
            )
            .map(|r| (r.asset, r.race))
    };
    let Some((model, drawn_race)) = resolved else {
        return;
    };
    if let Some(old) = drawn {
        commands.entity(old.model).despawn();
    }
    commands
        .entity(entity)
        .remove::<(
            character::AnimatedCharacter,
            character::Model,
            Mesh3d,
            MeshMaterial3d<StandardMaterial>,
            Overhead,
        )>()
        .insert(OwnLook(race, gender, size));
    if let Some(prepared) = model {
        let scale = super::Drawn::of(client, world, (drawn_race, gender, size)).scale;
        character::spawn(commands, entity, prepared, body.feet_offset, scale);
    } else if eq_client_core::races::drawn(race) {
        let height = eq_client_core::size_or_default(race, size).clamp(1.0, 6.0);
        commands.entity(entity).insert((
            Mesh3d(meshes.add(Capsule3d::new(0.5, height - 1.0))),
            MeshMaterial3d(materials.add(StandardMaterial {
                base_color: Color::srgb(0.1, 0.45, 0.95),
                perceptual_roughness: 0.7,
                ..default()
            })),
            Overhead(height / 2.0),
        ));
    }
}
