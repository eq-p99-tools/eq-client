//! Checklist state reported by the local harness: the model is the script
//! crate's; its export and its window are here.
pub(super) use eq_client_script::control::runbook::*;

use crate::online::OnlineState;

pub(super) mod export;
pub(super) mod view;

/// Only a currently connected, non-transferring online admission can scope a report.
pub(super) fn admission_id(online: &OnlineState) -> Option<u64> {
    let world = online.world();
    world
        .session_id()
        .filter(|_| online.enabled && world.connected() && world.pending_transfer().is_none())
}
