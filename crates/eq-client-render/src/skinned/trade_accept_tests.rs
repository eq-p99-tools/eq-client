//! Synthetic skin controls through the normal click, window and refusal paths.
use super::*;
use crate::{
    give,
    online::{OnlineState, testing},
    outbox::Outbox,
    windows::Shown,
};
use eq_client_core::{
    ClientCommand, SpawnKind, WorldEvent, WorldUpdate,
    exchange::{ExchangeUpdate, TradeAnswer, TradeCommand},
    stamp::{Admitted, Stamped},
};
use std::sync::{Mutex, mpsc};

const XML: &str = r#"<XML>
<Button item="Accept"><ScreenID>TRDW_Trade_Button</ScreenID><Size><CX>70</CX><CY>25</CY></Size><Text>Trade</Text></Button>
<Button item="Cancel"><ScreenID>TRDW_Cancel_Button</ScreenID><Size><CX>70</CX><CY>25</CY></Size><Text>Cancel</Text></Button>
<Screen item="SyntheticTrade"><Size><CX>200</CX><CY>100</CY></Size><Pieces>Accept</Pieces><Pieces>Cancel</Pieces></Screen>
</XML>"#;

#[allow(clippy::needless_pass_by_value)]
fn draw_trade(mut commands: Commands, mut art: crate::sheets::Art) {
    let screen = eq_client_assets::sidl::Library::parse("<XML/>", "<XML/>")
        .unwrap()
        .screen(XML, "SyntheticTrade")
        .unwrap();
    commands.spawn(Node::default()).with_children(|parent| {
        tree::draw(
            parent,
            &screen,
            &mut art,
            &Context {
                id: WindowId::Trade,
                paperdoll: None,
                depth: 0,
                tab_frame: None,
            },
        );
    });
}

struct Host {
    app: App,
    sent: mpsc::Receiver<ClientCommand>,
    news: mpsc::Sender<WorldUpdate>,
    accept: Entity,
    cancel: Entity,
}

impl Host {
    fn new() -> Self {
        let mut app = crate::testing::app();
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 1, testing::player(7));
        let mut peer = testing::pet(50, 0);
        peer.kind = SpawnKind::Player;
        peer.name = "Peer".into();
        testing::spawns(&mut online, vec![peer]);
        testing::news(
            &mut online,
            [WorldEvent::Exchange(ExchangeUpdate::Taken { from: 50 })],
        );
        let (tx, sent) = mpsc::sync_channel(8);
        let (news, updates) = mpsc::channel();
        app.insert_resource(online)
            .insert_resource(Outbox::new(Some(tx)))
            .insert_resource(crate::online::Updates(Mutex::new(Some(updates))))
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>()
            .init_resource::<crate::button_trace::Drawn>()
            .add_systems(Startup, draw_trade)
            .add_systems(
                Update,
                (
                    crate::online::receive,
                    give::buttons,
                    items::close,
                    give::window,
                    buttons,
                    crate::outbox::show,
                )
                    .chain(),
            );
        crate::clicks::testing::install(&mut app);
        app.update();
        let mut controls = app.world_mut().query::<(Entity, &SkinId)>();
        let accept = controls
            .iter(app.world())
            .find(|(_, id)| id.id == "TRDW_Trade_Button")
            .unwrap()
            .0;
        let cancel = controls
            .iter(app.world())
            .find(|(_, id)| id.id == "TRDW_Cancel_Button")
            .unwrap()
            .0;
        // No installed textures in this fixture; retain a drawable image so
        // the real state-presentation system records its on/off decision.
        app.world_mut()
            .entity_mut(accept)
            .insert(ImageNode::default());
        assert!(app.world().get::<give::GiveButton>(accept).is_some());
        assert!(app.world().get::<Closes>(accept).is_none());
        assert!(app.world().get::<SkinButton>(accept).is_some());
        Self {
            app,
            sent,
            news,
            accept,
            cancel,
        }
    }
    fn hear(&mut self, event: WorldEvent) {
        self.news.send(WorldUpdate::Game(event)).unwrap();
        self.app.update();
    }
    fn click(&mut self) {
        crate::clicks::testing::click(&mut self.app, self.accept);
    }
    fn open(&self) -> bool {
        self.app
            .world()
            .resource::<Shown>()
            .is_open(WindowId::Trade)
    }
    fn on(&self) -> bool {
        self.app
            .world()
            .resource::<crate::button_trace::Drawn>()
            .is_on(self.accept)
            .unwrap()
    }
    fn exchange(&self) -> &eq_client_core::world::Exchange {
        self.app
            .world()
            .resource::<OnlineState>()
            .world()
            .exchange()
            .unwrap()
    }
}

#[test]
fn player_trade_skin_accept_stays_open_across_partner_updates_and_coin_resets() {
    for (distance, hidden) in [(0.0, false), (21.0, false), (1000.0, true)] {
        let mut host = Host::new();
        let mut peer = testing::pet(50, 0);
        peer.kind = SpawnKind::Player;
        peer.position.x = distance;
        peer.invisible = hidden;
        host.hear(WorldEvent::Spawns(vec![peer]));
        assert!(host.open());
        assert!(host.sent.try_recv().is_err());
        host.click();
        host.app.update();
        assert!(matches!(
            host.sent.try_recv(),
            Ok(ClientCommand::Trade(Stamped {
                command: TradeCommand::Accept,
                ..
            }))
        ));
        assert!(
            host.sent.try_recv().is_err(),
            "accept must never also cancel"
        );
        assert!(host.open() && host.exchange().given && host.on());
        host.hear(WorldEvent::Exchange(ExchangeUpdate::Accepted { by: 50 }));
        assert_eq!(
            give::ink(
                host.app.world().resource::<OnlineState>().world(),
                give::Side::Theirs
            ),
            crate::theme::AGREED
        );
        host.hear(WorldEvent::Exchange(ExchangeUpdate::Coins {
            coin: eq_client_core::money::Coin::Gold,
            amount: 2,
        }));
        assert!(
            host.open()
                && !host.exchange().given
                && !host.exchange().partner_accepted
                && !host.on()
        );
        assert!(host.sent.try_recv().is_err());
        host.click();
        assert!(matches!(
            host.sent.try_recv(),
            Ok(ClientCommand::Trade(Stamped {
                command: TradeCommand::Accept,
                ..
            }))
        ));
    }
}

#[test]
fn trade_skin_cancel_and_server_refusal_still_close_without_extra_cancels() {
    let mut host = Host::new();
    host.click();
    let _ = host.sent.try_recv().unwrap();
    host.hear(WorldEvent::TradeAnswer(Admitted {
        session_id: 1,
        event: TradeAnswer::Refused {
            reason: "Synthetic server refusal".into(),
        },
    }));
    assert!(!host.open());
    assert!(host.sent.try_recv().is_err());
    assert!(
        host.app
            .world()
            .resource::<crate::chat::ChatState>()
            .history
            .lines(eq_client_core::chat::ChatTab::System)
            .into_iter()
            .any(|(_, line)| line.message.text.contains("Synthetic server refusal"))
    );
    let mut host = Host::new();
    crate::clicks::testing::click(&mut host.app, host.cancel);
    assert!(matches!(
        host.sent.try_recv(),
        Ok(ClientCommand::Trade(Stamped {
            command: TradeCommand::Cancel,
            ..
        }))
    ));
    assert!(!host.open());
    assert!(host.sent.try_recv().is_err());
}

#[test]
fn refused_trade_click_stays_open_unaccepted_and_reports_the_outbox_refusal() {
    let mut host = Host::new();
    host.app.insert_resource(Outbox::new(None));
    host.click();
    assert!(host.open() && !host.exchange().given && !host.on());
    assert!(host.sent.try_recv().is_err());
    assert!(
        host.app
            .world()
            .resource::<crate::chat::ChatState>()
            .history
            .lines(eq_client_core::chat::ChatTab::System)
            .into_iter()
            .any(|(_, line)| line.message.text == crate::outbox::Refusal::Offline.text())
    );
}
