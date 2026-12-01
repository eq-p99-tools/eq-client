//! The player's body as movement measures it.
use bevy::prelude::Component;

/// The player's body: how far its feet are under its origin, how tall its
/// collision is, and the size it is drawn at.
#[derive(Component, Clone, Copy)]
pub(crate) struct PlayerBody {
    /// How far the feet are under the model's origin.
    pub(crate) feet_offset: f32,
    /// The height the body collides with.
    pub(crate) height: f32,
    /// The size the player is drawn at, which picks its walker size on the
    /// navigation mesh. Its collision height is still the model's own.
    pub(crate) size: f32,
}

impl PlayerBody {
    /// The walker size the player plans on the navigation mesh by: its
    /// drawn size, but never shorter than its collision height, so the mesh
    /// offers no way its body's own checks would refuse. Its size alone
    /// once collision follows the size.
    pub(crate) fn mesh_size(&self) -> f32 {
        self.size.max(self.height)
    }
}
