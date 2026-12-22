//! The pages of a tab box whose tabs wrap onto more rows. The skin places a
//! page's pieces for one row of tabs. Each further row takes its height from
//! the page: its lists give the height up, and the page scrolls only where
//! that leaves a piece of fixed size cut off.
//!
//! The original never has a second row: it draws equal tabs in one and cuts
//! their names short (0x5a3c80). Keeping whole names is this client's choice.
use super::{SkinPage, extensions, frame::Insets};
use bevy::prelude::*;
use eq_client_assets::{
    sidl::{Anchor, Anchors, Element},
    ui::Area,
};
use std::collections::BTreeMap;

type Piece = (String, Element);

/// The least height a page leaves its list: its heading and three rows.
const LEAST_LIST: f32 = 60.0;

/// Where a page's pieces lie, inside its frame. [`fit`] keeps it as large as
/// the page is drawn, and its pieces follow it as a window's follow the window.
#[derive(Component)]
pub(crate) struct Inside {
    /// The page's viewport, which lies under its tab box's tabs.
    pub(super) page: Entity,
    /// The page frame's edges.
    pub(super) insets: Insets,
    /// The least height the page's pieces need.
    pub(super) least: f32,
}

/// A page's pieces as they follow its height, from `height` inside its frame
/// as the skin places them, with the least height they need. A list the skin
/// gives a fixed place follows the page's bottom when nothing lies below it.
pub(super) fn following(pieces: &[Piece], height: f32) -> (Vec<Piece>, f32) {
    let placed: Vec<Area> = pieces
        .iter()
        .filter_map(|(_, element)| area(element, height))
        .filter(|area| area.height > 0.0)
        .collect();
    let mut pieces = pieces.to_vec();
    for (_, element) in &mut pieces {
        if let Element::Listbox(list) = element
            && list.anchors.is_none()
            && let Some(area) = list.area
            && !placed.iter().any(|other| other.y >= area.y + area.height)
        {
            list.anchors = Some(Anchors {
                left: Anchor::Start(area.x),
                top: Anchor::Start(area.y),
                right: Anchor::Start(area.x + area.width),
                bottom: Anchor::End(height - area.y - area.height),
            });
        }
    }
    let least = pieces
        .iter()
        .filter_map(|(_, element)| least(element, height))
        .fold(0.0, f32::max);
    (pieces, least.min(height))
}

/// How a piece stretches with its container, when the skin anchors it.
const fn anchors(element: &Element) -> Option<Anchors> {
    match element {
        Element::Button(button) => button.anchors,
        Element::InvSlot(slot) => slot.anchors,
        Element::View(view) => view.anchors,
        Element::Combobox(combobox) => combobox.anchors,
        Element::Listbox(list) => list.anchors,
        Element::Label(label) => label.anchors,
        Element::TextBox(text) => text.anchors,
        _ => None,
    }
}

/// Where a piece lies in a page this high; None for one that fills it.
fn area(element: &Element, height: f32) -> Option<Area> {
    anchors(element).map_or_else(
        || extensions::placed(element),
        |anchors| Some(anchors.within(0.0, height)),
    )
}

/// The least page height that shows enough of a piece: all of one with its
/// own height, and a list's first rows, with what the skin leaves below it.
fn least(element: &Element, height: f32) -> Option<f32> {
    let follows = matches!(
        anchors(element),
        Some(Anchors {
            bottom: Anchor::End(_),
            ..
        })
    );
    match (element, area(element, height)) {
        (Element::Listbox(_), None) => Some(LEAST_LIST),
        (Element::Listbox(_), Some(area)) if follows => {
            Some(height - (area.height - LEAST_LIST).max(0.0))
        }
        (_, Some(area)) if !follows => Some(area.y + area.height),
        _ => None,
    }
}

/// Gives every page of a tab box the size its chosen page was laid out with,
/// before its pieces follow it, so a page is ready when its tab is chosen.
pub(crate) fn fit(
    mut insides: Query<(&Inside, &mut Node)>,
    pages: Query<(&ComputedNode, &ChildOf), With<SkinPage>>,
) {
    let shown: BTreeMap<Entity, Vec2> = pages
        .iter()
        .filter(|(page, _)| page.size().cmpgt(Vec2::ZERO).all())
        .map(|(page, tab_box)| (tab_box.parent(), page.size() * page.inverse_scale_factor()))
        .collect();
    for (inside, mut node) in &mut insides {
        let Some(page) = pages
            .get(inside.page)
            .ok()
            .and_then(|(_, tab_box)| shown.get(&tab_box.parent()))
        else {
            continue;
        };
        let width = (page.x - inside.insets.left - inside.insets.right).max(0.0);
        let height = (page.y - inside.insets.top - inside.insets.bottom).max(inside.least);
        if (node.width, node.height) != (px(width), px(height)) {
            node.width = px(width);
            node.height = px(height);
        }
    }
}
