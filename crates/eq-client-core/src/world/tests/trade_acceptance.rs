//! Synthetic received exchange state, independent of the renderer.
use super::*;
use crate::{GameDialect, exchange::ExchangeUpdate};

#[test]
fn a_local_review_or_its_refusal_leaves_the_open_exchange_intact() {
    use crate::exchange::{Partner, TradeReview};

    let mut world = admitted();
    world.offer_trade(8);
    game(
        &mut world,
        WorldEvent::Exchange(ExchangeUpdate::Opened { with: 8 }),
    );
    let before = world.exchange().unwrap().clone();
    assert!(before.open);
    let answer = |session_id, event| WorldEvent::TradeAnswer(Admitted { session_id, event });
    let reviewed = TradeAnswer::Reviewed(Box::new(TradeReview {
        review_id: 2,
        with_id: 8,
        partner: Partner::Npc,
        slots: 4,
        worker_revision: 3,
        mine: [None; 8],
        theirs: [None; 8],
        given: Coins::default(),
        offered: Coins::default(),
        partner_accepted: false,
    }));
    let changes = game(&mut world, answer(1, reviewed));
    assert!(!changes.trade && changes.notices.is_empty());
    assert_eq!(world.exchange(), Some(&before));
    let refused = TradeAnswer::ReviewRefused {
        reason: "Terms changed".into(),
    };
    assert!(game(&mut world, answer(2, refused.clone())).ignored());
    let changes = game(&mut world, answer(1, refused));
    assert!(!changes.trade);
    assert_eq!(
        changes.notices,
        [Notice::GiveRefused("Terms changed".into())]
    );
    assert_eq!(world.exchange(), Some(&before));
}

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
