//! Synthetic received exchange state, independent of the renderer.
use super::*;
use crate::{GameDialect, exchange::ExchangeUpdate};

#[test]
fn trade_acceptance_is_silent_and_only_titanium_partner_items_make_a_notice() {
    for generation in [GameDialect::Titanium, GameDialect::EqMac, GameDialect::Rof2] {
        let mut world = admitted();
        world.carry_as(generation);
        let mut peer = spawn(50);
        peer.kind = SpawnKind::Player;
        peer.name = "Peer".into();
        game(&mut world, WorldEvent::Spawns(vec![peer]));
        game(
            &mut world,
            WorldEvent::Exchange(ExchangeUpdate::Taken { from: 50 }),
        );
        world.give();
        let changes = game(
            &mut world,
            WorldEvent::Exchange(ExchangeUpdate::Accepted { by: 50 }),
        );
        assert_eq!(changes.notices, Vec::<Notice>::new());
        let changes = game(
            &mut world,
            WorldEvent::Exchange(ExchangeUpdate::Offered {
                index: 0,
                item: Box::new(chest()),
            }),
        );
        let expected = if generation == GameDialect::Titanium {
            vec![Notice::TradeItemOffered {
                partner: "Peer".into(),
                item: "Chest".into(),
            }]
        } else {
            Vec::new()
        };
        assert_eq!(changes.notices, expected);
        let exchange = world.exchange().unwrap();
        assert!(!exchange.given && !exchange.partner_accepted);
        world.give();
        game(
            &mut world,
            WorldEvent::Exchange(ExchangeUpdate::Accepted { by: 50 }),
        );
        game(
            &mut world,
            WorldEvent::Exchange(ExchangeUpdate::AcceptsReset),
        );
        let exchange = world.exchange().unwrap();
        assert!(!exchange.given && !exchange.partner_accepted);
    }
}
