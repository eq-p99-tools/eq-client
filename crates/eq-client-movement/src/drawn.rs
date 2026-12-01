//! Where the player's model is drawn, as a plain value.
use glam::{Quat, Vec3};

/// Where the player's model is drawn: its position, the way it faces and
/// its scale. It holds what the engine's transform of the player holds, so
/// the two convert without loss.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    /// The model's position.
    pub translation: Vec3,
    /// The way the model faces.
    pub rotation: Quat,
    /// The model's scale.
    pub scale: Vec3,
}

impl Default for Drawn {
    fn default() -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        }
    }
}

impl Drawn {
    /// A model at the origin, facing the default way at full scale.
    #[cfg(any(test, feature = "testing"))]
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// A model at this position, facing the default way at full scale.
    pub fn from_translation(translation: Vec3) -> Self {
        Self {
            translation,
            ..Self::default()
        }
    }

    /// A model at these coordinates, facing the default way at full scale.
    #[cfg(any(test, feature = "testing"))]
    pub fn from_xyz(x: f32, y: f32, z: f32) -> Self {
        Self::from_translation(Vec3::new(x, y, z))
    }

    /// A model at the origin at this scale.
    #[cfg(any(test, feature = "testing"))]
    pub fn from_scale(scale: Vec3) -> Self {
        Self {
            scale,
            ..Self::default()
        }
    }

    /// A model at the origin facing this way.
    #[cfg(any(test, feature = "testing"))]
    pub fn from_rotation(rotation: Quat) -> Self {
        Self::default().with_rotation(rotation)
    }

    /// The same model facing this way.
    #[must_use]
    pub const fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }
}
