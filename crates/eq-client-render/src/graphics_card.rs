//! Keeps off what the graphics card can't draw, and tells the player.

use crate::online::OnlineState;
use crate::options::OptionsState;
use bevy::{prelude::*, render::renderer::RenderAdapterInfo};
use eq_client_core::graphics_card::{GraphicsCard, held_off};
use eq_client_core::qol::Fix;
use wgpu::AdapterInfo;

/// What the player is told in the chat.
const WORDS: &str = "Better Water and Rich Lighting are off, with the shadows they draw: \
                     their shaders crash this graphics card's driver.";

/// What the card rule needs to know of the renderer's card.
pub(crate) fn card(info: &AdapterInfo) -> GraphicsCard<'_> {
    GraphicsCard {
        linux: cfg!(target_os = "linux"),
        vulkan: info.backend == wgpu::Backend::Vulkan,
        vendor: info.vendor,
        device: info.device,
        driver: &info.driver,
    }
}

/// Holds the settings off before the first frame draws with them.
fn hold(adapter: Option<Res<RenderAdapterInfo>>, options: Option<ResMut<OptionsState>>) {
    let (Some(adapter), Some(mut options)) = (adapter, options) else {
        return;
    };
    let held = held_off(&card(&adapter));
    if !held.is_empty() {
        options.hold_off(held);
        warn!("{}: {WORDS}", adapter.name);
    }
}

/// Says in the chat, at each world entry, what this card goes without.
fn say(
    online: Res<OnlineState>,
    options: Option<Res<OptionsState>>,
    chat: Option<ResMut<crate::chat::ChatState>>,
    mut was_in: Local<bool>,
) {
    let entered = online.in_world() && !*was_in;
    *was_in = online.in_world();
    let held = options.is_some_and(|options| options.held(Fix::RichLighting));
    if let Some(mut chat) = chat
        && entered
        && held
    {
        chat.history
            .push(crate::chat::system_line(crate::chat::Said::own(WORDS)));
    }
}

/// Registers the hold on what the graphics card can't draw.
pub(crate) fn install(app: &mut App) {
    // Before the new lines of the chat are looked at.
    app.add_systems(Startup, hold).add_systems(
        Update,
        say.in_set(crate::Stage::Begin)
            .before(crate::attention::watch),
    );
}

#[cfg(test)]
mod tests;
