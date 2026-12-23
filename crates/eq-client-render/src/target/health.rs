//! Health gauge controls for the player's own window and the group.
use bevy::prelude::*;

/// A health gauge and its place among the other members, or the player.
#[derive(Component, Clone, Copy)]
pub(crate) struct Health(pub(crate) Option<u8>);
