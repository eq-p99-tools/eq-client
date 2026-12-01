//! An optional caller-authored world identity, checked before every driver turn.
use crate::online::OnlineState;

pub(crate) use eq_client_script::ExpectedWorld;

/// The world a run started now would be for. Transfers withdraw the identity
/// immediately, even before a new admission.
pub(crate) fn current(online: &OnlineState) -> Option<ExpectedWorld> {
    let world = online.world();
    let admission_id = world
        .session_id()
        .filter(|_| online.enabled && world.connected() && world.pending_transfer().is_none())?;
    Some(ExpectedWorld {
        admission_id,
        zone: world.zone().to_owned(),
    })
}

/// Why a run for `expected` may not go on in the world as it is now.
pub(crate) fn refusal(expected: &ExpectedWorld, online: &OnlineState) -> Option<String> {
    expected.refused_by(current(online).as_ref())
}
