//! Settings held off on graphics cards whose driver can't draw them.

use crate::qol::Fix;

/// What the renderer knows of the card it draws with.
#[derive(Clone, Copy, Debug)]
pub struct GraphicsCard<'a> {
    /// Whether the client runs on Linux.
    pub linux: bool,
    /// Whether it draws with Vulkan.
    pub vulkan: bool,
    /// The card maker's PCI id.
    pub vendor: u32,
    /// The card's PCI device id.
    pub device: u32,
    /// The driver's name, as it reports it.
    pub driver: &'a str,
}

/// NVIDIA's PCI maker id.
const NVIDIA: u32 = 0x10de;

/// The settings this run keeps off on `card`, whatever the player chose.
///
/// On a Pascal card (`GeForce` 10 series) with NVIDIA's Linux driver, drawing
/// Better Water's or Rich Lighting's shader faults the card (Xid 13) and can
/// end the desktop session. Watched on a GTX 1070 with driver 580.196.07, the
/// last branch that drives these cards; inferred for the other Pascal cards.
/// Windows and the open-source driver are untried, so they keep both.
/// Labelled departure `pascal-cards-go-without-heavy-shaders`.
#[must_use]
pub fn held_off(card: &GraphicsCard) -> &'static [Fix] {
    // The device ids of GP100 (two ranges) and of GP102 to GP108.
    let pascal = matches!(card.device, 0x15c0..=0x15ff | 0x1720..=0x172f | 0x1b00..=0x1d7f);
    if card.linux && card.vulkan && card.vendor == NVIDIA && card.driver == "NVIDIA" && pascal {
        &[Fix::BetterWater, Fix::RichLighting]
    } else {
        &[]
    }
}

#[cfg(test)]
mod tests;
