//! Where the admission is, as the world keeps it: the zone's name and
//! number, and what its header said of its clips, gravity, heights and
//! model scale. [`Place`] owns them.
use crate::{ZoneHeights, zones::ZoneDescription};

/// What the world keeps of the admission's zone and its header.
#[derive(Default)]
pub(super) struct Place {
    /// The zone's short name, as the server gave it.
    name: String,
    /// The zone's number, as the server gave it at entry.
    number: Option<u16>,
    far_clip: Option<f32>,
    /// The zone header's minimum clip, once this admission's header came.
    min_clip: Option<f32>,
    /// The zone header's gravity, once this admission's header came.
    gravity: Option<f32>,
    /// The zone header's top (`max_z`) and lowest height (its underworld),
    /// once this admission's header came.
    heights: Option<ZoneHeights>,
    /// The zone header's classic model scale flag, as it came; None until
    /// this admission's header comes, and where the generation has none.
    classic_model_scale_flag: Option<u32>,
}

impl Place {
    /// The zone's short name, as the server gave it.
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// The zone's number; None before the first entry.
    pub(super) const fn number(&self) -> Option<u16> {
        self.number
    }

    /// The zone's long name, from the zone list, or its short name for a
    /// zone the list lacks.
    pub(super) fn long_name(&self) -> &str {
        crate::zones::long_name(&self.name).unwrap_or(&self.name)
    }

    /// The zone's far clip distance, when the server gave one.
    pub(super) const fn far_clip(&self) -> Option<f32> {
        self.far_clip
    }

    /// The header's minimum clip; None until this admission's header comes.
    pub(super) const fn min_clip(&self) -> Option<f32> {
        self.min_clip
    }

    /// The header's gravity; None until this admission's header comes.
    pub(super) const fn gravity(&self) -> Option<f32> {
        self.gravity
    }

    /// The header's top and lowest heights; None until this admission's
    /// header comes.
    pub(super) const fn heights(&self) -> Option<ZoneHeights> {
        self.heights
    }

    /// The header's classic model scale flag, as it came.
    pub(super) const fn classic_model_scale_flag(&self) -> Option<u32> {
        self.classic_model_scale_flag
    }

    /// A zone header, at entry or sent again mid-zone, sets the far clip to
    /// its maximum clip when it gives one, and keeps its minimum clip.
    pub(super) fn described(&mut self, description: &ZoneDescription) {
        self.gravity = Some(description.gravity);
        self.heights = Some(ZoneHeights {
            top: description.max_z,
            underworld: description.underworld,
        });
        self.min_clip = Some(description.min_clip).filter(|min| min.is_finite());
        self.classic_model_scale_flag = description.classic_model_scale_flag;
        let clip = description.max_clip;
        if clip.is_finite() && clip > 0.0 {
            self.far_clip = Some(clip);
        }
    }

    /// A new admission names its zone and the far clip it starts with; what
    /// the last zone's header said is done with.
    pub(super) fn entered(&mut self, zone: &str, number: u16, far_clip: Option<f32>) {
        zone.clone_into(&mut self.name);
        self.number = Some(number);
        self.far_clip = far_clip;
        self.min_clip = None;
        self.gravity = None;
        self.heights = None;
        self.classic_model_scale_flag = None;
    }
}
