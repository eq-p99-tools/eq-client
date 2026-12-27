//! Windowless control has no native player input source.
use eq_client_core::world::ClientWorld;
use serde_json::Value;

pub(crate) use eq_client_script::control::play::{empty_cursor, target};

pub(crate) fn snapshot(
    world: &ClientWorld,
    connection: u64,
    actors: &mut Vec<(u16, u64)>,
) -> Value {
    let mut value = eq_client_script::control::observe::snapshot(world, connection, actors);
    if !value.is_null() {
        value["player_input_revision"] = 0.into();
        value["player_active"] = false.into();
    }
    value
}
