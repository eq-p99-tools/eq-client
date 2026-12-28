//! Server-specific agent rules.
use eq_client_core::{FULL_TURN, server_rules::Server};

// EQEmu's CalculateHeadingAngleBetweenPositions resolves equal XY to
// 255.75 (south). IsFacingMob checks this even at zero distance.
pub(crate) fn coincident_attack_heading(server: Server) -> Option<f32> {
    (server == Server::EqEmu).then_some(FULL_TURN / 2.)
}
