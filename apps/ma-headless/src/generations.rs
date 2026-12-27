//! Installation rules for the windowless host.
use eq_client_assets::{
    spells::Layout,
    ui::{Detected, InstalledClient},
};
use std::path::Path;

// The private host currently supports only this installation. Ambiguous or
// missing data must never grant a gem press.
pub(crate) fn spell_layout(path: &Path) -> Option<Layout> {
    match InstalledClient::detect(path) {
        Detected::Clear(client @ InstalledClient::Titanium) => Some(client.spell_file()),
        _ => None,
    }
}
