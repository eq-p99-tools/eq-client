//! Display and interface choices stored with the other character options.
use std::fmt::Write;

/// A selected system font family, or the installed client's default family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiFont {
    bytes: [u8; 128],
    len: u8,
}

impl Default for UiFont {
    fn default() -> Self {
        Self {
            bytes: [0; 128],
            len: 0,
        }
    }
}

impl UiFont {
    /// A family name from the system font database. Empty restores the default.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        if name.len() > 128 || name.chars().any(char::is_control) {
            return None;
        }
        let mut font = Self {
            len: u8::try_from(name.len()).ok()?,
            ..Self::default()
        };
        font.bytes[..name.len()].copy_from_slice(name.as_bytes());
        Some(font)
    }

    /// A name, or the empty string for the installed client's default.
    #[must_use]
    pub fn name(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

/// A Display or Advanced drop-down. Values are indices in its choice list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayChoice {
    /// Flat or rendered sky background.
    Sky,
    /// Cover drawn during zone loading.
    LoadingScreen,
    /// Water's directional sky reflection texture dimensions.
    SkyReflectionSize,
    /// Cadence for refreshing the water reflection texture.
    SkyUpdateInterval,
}

impl DisplayChoice {
    const ALL: [Self; 4] = [
        Self::Sky,
        Self::LoadingScreen,
        Self::SkyReflectionSize,
        Self::SkyUpdateInterval,
    ];

    /// Labels in the order the display selector presents them.
    #[must_use]
    pub const fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Sky => &["Off", "Simple", "Complex"],
            Self::LoadingScreen => &["None", "Loading Art"],
            Self::SkyReflectionSize => &["32", "64", "128", "256"],
            Self::SkyUpdateInterval => &["Every frame", "100 ms", "250 ms", "500 ms", "1 second"],
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Sky => "sky_detail",
            Self::LoadingScreen => "loading_screen",
            Self::SkyReflectionSize => "sky_reflection_size",
            Self::SkyUpdateInterval => "sky_update_interval",
        }
    }
}

/// Options with no effect on session state or movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Presentation {
    /// Interface font family.
    pub ui_font: UiFont,
    /// Whether remote actor posing changes rate with distance.
    pub lod: bool,
    /// The distance range for full-rate actor poses, in percent.
    pub lod_bias: u16,
    /// Remote actor drawing distance, in percent of the scene's far plane.
    pub actor_clip: u16,
    /// Sun shadows on the scene.
    pub shadows: bool,
    /// Shadow distance, in percent of the renderer's default reach.
    pub shadow_clip: u16,
    /// Dynamic vertex lighting on native interior surfaces.
    pub advanced_lighting: bool,
    /// Display gamma in hundredths.
    pub gamma: u16,
    sky: u8,
    loading_screen: u8,
    reflection_size: u8,
    update_interval: u8,
}

impl Default for Presentation {
    fn default() -> Self {
        Self {
            ui_font: UiFont::default(),
            lod: false,
            lod_bias: 50,
            actor_clip: 100,
            shadows: false,
            shadow_clip: 100,
            advanced_lighting: true,
            gamma: 100,
            sky: 1,
            loading_screen: 1,
            reflection_size: 1,
            update_interval: 2,
        }
    }
}

impl Presentation {
    /// The current index for this choice.
    #[must_use]
    pub const fn selected(&self, choice: DisplayChoice) -> usize {
        let index = match choice {
            DisplayChoice::Sky => self.sky,
            DisplayChoice::LoadingScreen => self.loading_screen,
            DisplayChoice::SkyReflectionSize => self.reflection_size,
            DisplayChoice::SkyUpdateInterval => self.update_interval,
        };
        index as usize
    }

    /// Changes this choice if the index names a real entry.
    pub fn select(&mut self, choice: DisplayChoice, index: usize) {
        if index >= choice.labels().len() {
            return;
        }
        let Ok(index) = u8::try_from(index) else {
            return;
        };
        *match choice {
            DisplayChoice::Sky => &mut self.sky,
            DisplayChoice::LoadingScreen => &mut self.loading_screen,
            DisplayChoice::SkyReflectionSize => &mut self.reflection_size,
            DisplayChoice::SkyUpdateInterval => &mut self.update_interval,
        } = index;
    }

    /// The dimensions of the sky reflection texture in pixels.
    #[must_use]
    pub const fn reflection_size(&self) -> u32 {
        32 << self.reflection_size
    }

    /// Seconds between reflection updates. Zero means no cadence limit.
    #[must_use]
    pub fn reflection_interval(&self) -> f64 {
        [0.0, 0.1, 0.25, 0.5, 1.0][usize::from(self.update_interval)]
    }

    pub(super) fn read(&mut self, key: &str, value: &str) -> bool {
        if key == "ui_font" {
            if let Some(font) = UiFont::named(value) {
                self.ui_font = font;
            }
            return true;
        }
        let Some(choice) = DisplayChoice::ALL
            .into_iter()
            .find(|choice| choice.key() == key)
        else {
            return false;
        };
        if let Ok(index) = value.parse() {
            self.select(choice, index);
        }
        true
    }

    pub(super) fn write(&self, text: &mut String) {
        let _ = writeln!(text, "ui_font = {}", self.ui_font.name());
        for choice in DisplayChoice::ALL {
            let _ = writeln!(text, "{} = {}", choice.key(), self.selected(choice));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{Level, Options, Toggle};

    #[test]
    fn windows_display_choices_and_frame_cap_survive_a_profile_reload() {
        let mut options = Options::default();
        options.presentation.ui_font = UiFont::named("Segoe UI").unwrap();
        for (choice, value) in [
            (DisplayChoice::Sky, 2),
            (DisplayChoice::LoadingScreen, 0),
            (DisplayChoice::SkyReflectionSize, 3),
            (DisplayChoice::SkyUpdateInterval, 4),
        ] {
            options.presentation.select(choice, value);
        }
        options.set(Toggle::LevelOfDetail, true);
        options.set(Toggle::SceneShadows, true);
        options.set(Toggle::AdvancedLighting, false);
        for (level, value) in [
            (Level::Gamma, 160),
            (Level::LodBias, 30),
            (Level::ActorClipPlane, 50),
            (Level::ShadowClipPlane, 75),
            (Level::MaxFps, 45),
        ] {
            options.set_level(level, value);
        }
        let loaded = Options::read(&options.text(), Options::default());
        assert_eq!(loaded.presentation, options.presentation);
        assert_eq!(loaded.frame_cap(), Some(45));
        assert_eq!(loaded.presentation.reflection_size(), 256);
        assert!((loaded.presentation.reflection_interval() - 1.0).abs() < f64::EPSILON);
        let corrupted = Options::read("sky_detail = 99\ngamma = 0\n", options);
        assert_eq!(corrupted.presentation, loaded.presentation);
    }
}
