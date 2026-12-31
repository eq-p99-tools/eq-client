//! The player's body as movement measures it.

/// The player's body: how far its feet are under its origin, how tall its
/// collision is, and the size it is drawn at.
#[derive(Clone, Copy)]
#[cfg_attr(feature = "bevy", derive(bevy_ecs::component::Component))]
pub struct PlayerBody {
    /// How far the feet are under the model's origin.
    pub feet_offset: f32,
    /// The height the body collides with.
    pub height: f32,
    /// The size the player is drawn at, which picks its walker size on the
    /// navigation mesh. Its collision height is still the model's own.
    pub size: f32,
}

impl PlayerBody {
    /// Sample swim depth at the accepted player position, even on frames
    /// where no movement step ran.
    pub fn swimming(
        &self,
        collision: &eq_client_core::movement::CollisionWorld,
        position: eq_client_core::WorldPosition,
    ) -> bool {
        let origin = glam::Vec3::from_array(eq_client_core::render_position(position));
        collision.in_swimmable_water(origin - glam::Vec3::Y * self.feet_offset, self.height)
    }

    /// The walker size the player plans on the navigation mesh by: its
    /// drawn size, but never shorter than its collision height, so the mesh
    /// offers no way its body's own checks would refuse. Its size alone
    /// once collision follows the size.
    pub fn mesh_size(&self) -> f32 {
        self.size.max(self.height)
    }
}
