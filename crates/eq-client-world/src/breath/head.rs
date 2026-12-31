//! The engine stores the same head reference as the headless host.
pub use eq_client_movement::breath::head::*;

#[cfg(test)]
mod tests {
    use super::super::Unavailable;
    use super::*;
    use eq_client_state::online::testing;

    #[test]
    fn head_probe_distinguishes_missing_scale_from_a_conflicting_spawn() {
        use crate::online::OnlineState;

        let mut online = OnlineState::new(true);
        let player = testing::player(7);
        testing::admit(&mut online, 5, player.clone());
        let basis = reference("", "Example").unwrap();
        assert_eq!(
            basis.for_player(online.world(), &player),
            Err(Unavailable::MissingZoneScale)
        );
        let mut spawn = testing::pet(7, 9);
        spawn.kind = eq_client_core::SpawnKind::Player;
        spawn.pet_owner = None;
        spawn.race = player.race;
        spawn.gender = player.gender;
        spawn.size = 8.0;
        testing::spawns(&mut online, vec![spawn.clone()]);
        assert_eq!(
            basis.for_player(online.world(), &player),
            Err(Unavailable::ModelMismatch)
        );
        // A replacement record has its own model evidence.
        spawn.size = player.size;
        testing::spawns(&mut online, vec![spawn]);
        assert_eq!(
            basis.for_player(online.world(), &player),
            Err(Unavailable::MissingZoneScale)
        );
        testing::admit(&mut online, 6, player.clone());
        assert_eq!(
            basis.for_player(online.world(), &player),
            Err(Unavailable::MissingZoneScale)
        );
    }
}
