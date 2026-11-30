//! Interactive point purchases using admission-stamped received offers.
use eq_client_core::alternate_advancement::AdvancementCommand;
use eq_client_core::purchases::PurchaseCommand;
use std::time::{Duration, Instant};

use bevy::prelude::*;
use eq_client_assets::{db_strings::DbStrings, ui::InstalledClient};
use eq_client_core::{
    Capability, ClientCommand, GameDialect,
    options::Toggle,
    purchases::{Action, Update, leadership_cost, leadership_prerequisite},
    world::ClientWorld,
};

use crate::{
    confirm::{Asked, Question},
    online::OnlineState,
    options::OptionsState,
    outbox::Outbox,
    theme::{self, Size},
    windows::{self, Shown, WindowId},
};

const WINDOWS: [WindowId; 3] = [
    WindowId::AlternateAdvancement,
    WindowId::AdventureMerchant,
    WindowId::Leadership,
];
const AA_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purchase {
    Aa { rank: u32, cost: u32 },
    Points(Action),
}

impl Purchase {
    const fn window(self) -> WindowId {
        match self {
            Self::Aa { .. } => WindowId::AlternateAdvancement,
            Self::Points(Action::TrainLeadership { .. }) => WindowId::Leadership,
            Self::Points(Action::BuyAdventure { .. } | Action::OpenAdventure { .. }) => {
                WindowId::AdventureMerchant
            }
        }
    }

    const fn toggle(self) -> Toggle {
        match self {
            Self::Aa { .. } => Toggle::FastAaPurchase,
            Self::Points(Action::TrainLeadership { .. }) => Toggle::FastLeadershipPurchase,
            Self::Points(Action::BuyAdventure { .. } | Action::OpenAdventure { .. }) => {
                Toggle::FastAdventurePurchase
            }
        }
    }
}

/// A confirmation belongs to an exact received offer in one admission.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OfferKey {
    session: u64,
    purchase: Purchase,
}

struct Submitted {
    key: OfferKey,
    at: Instant,
    previous_result: Option<u64>,
}

#[derive(Resource, Default)]
pub(crate) struct PurchaseState {
    asking: Option<OfferKey>,
    submitted: Option<Submitted>,
    shown_catalog: Option<(u64, u64)>,
    feedback: Option<(u64, WindowId, String)>,
}

#[derive(Resource, Default)]
pub(crate) struct Titles(Option<DbStrings>);

impl Titles {
    pub(crate) fn load(folder: Option<&std::path::Path>, client: InstalledClient) -> Self {
        Self(folder.and_then(|folder| DbStrings::read(folder, client).ok()))
    }

    fn aa(&self, rank: &eq_client_core::alternate_advancement::Rank) -> String {
        self.0
            .as_ref()
            .and_then(|strings| strings.aa_title(rank.title_sid))
            .map_or_else(|| format!("Rank {}", rank.id), str::to_owned)
    }
}

#[derive(Component)]
pub(crate) struct Frame(WindowId);

#[derive(Debug, PartialEq, Eq)]
struct Offer {
    key: OfferKey,
    name: String,
    cost: u32,
}

#[derive(Component)]
pub(crate) struct List {
    window: WindowId,
    drawn: Option<(String, Vec<Offer>)>,
}

pub(crate) fn aa_available(world: &ClientWorld) -> bool {
    let titanium = match world.generation() {
        GameDialect::Titanium => true,
        GameDialect::EqMac | GameDialect::Rof2 => false,
    };
    titanium && world.connected() && world.can(Capability::AlternateAdvancement)
}

fn available(world: &ClientWorld, window: WindowId) -> bool {
    match window {
        WindowId::AlternateAdvancement => aa_available(world),
        WindowId::Leadership | WindowId::AdventureMerchant => {
            world.connected() && world.can(Capability::PointPurchases)
        }
        _ => false,
    }
}

fn current(world: &ClientWorld, key: OfferKey) -> bool {
    if !available(world, key.purchase.window()) || world.session_id() != Some(key.session) {
        return false;
    }
    let points = world.point_purchases();
    match key.purchase {
        Purchase::Aa { rank, cost } => world
            .alternate_advancement()
            .trainable()
            .any(|offer| offer.id == rank && offer.cost == cost),
        Purchase::Points(Action::TrainLeadership {
            ability,
            rank,
            cost,
        }) => {
            points
                .leadership
                .filter(|ranks| leadership_prerequisite(ability, ranks))
                .and_then(|ranks| ranks.get(usize::from(ability)).copied())
                == Some(rank)
                && leadership_cost(ability, rank) == Some(cost)
        }
        Purchase::Points(Action::BuyAdventure {
            merchant,
            revision,
            item,
            cost,
        }) => points.catalog.as_ref().is_some_and(|catalog| {
            catalog.merchant == merchant
                && catalog.revision == revision
                && catalog
                    .offers
                    .iter()
                    .any(|offer| offer.item == item && offer.cost == cost)
        }),
        Purchase::Points(Action::OpenAdventure { .. }) => false,
    }
}

pub(crate) fn question(world: &ClientWorld, key: OfferKey, titles: Option<&Titles>) -> String {
    if !current(world, key) {
        return "This offer is no longer available.".to_owned();
    }
    match key.purchase {
        Purchase::Aa { rank, cost } => {
            let name = world
                .alternate_advancement()
                .definition(rank)
                .zip(titles)
                .map_or_else(|| format!("rank {rank}"), |(rank, titles)| titles.aa(rank));
            format!("Train {name} for {cost} ability points?")
        }
        Purchase::Points(Action::BuyAdventure { item, cost, .. }) => {
            let name = world
                .point_purchases()
                .catalog
                .as_ref()
                .and_then(|catalog| catalog.offers.iter().find(|offer| offer.item == item))
                .map_or("this item", |offer| offer.name.as_str());
            format!("Buy {name} for {cost} adventure points?")
        }
        Purchase::Points(Action::TrainLeadership {
            ability,
            rank,
            cost,
        }) => {
            format!(
                "Train {} rank {} for {cost} leadership points?",
                leadership_name(ability),
                rank + 1
            )
        }
        Purchase::Points(Action::OpenAdventure { .. }) => String::new(),
    }
}

impl PurchaseState {
    fn submit(&mut self, world: &ClientWorld, outbox: &Outbox, key: OfferKey) {
        if self.submitted.is_some() || !current(world, key) {
            return;
        }
        self.feedback = None;
        if outbox
            .post(world, |stamp| match key.purchase {
                Purchase::Aa { rank, .. } => ClientCommand::Advancement(
                    stamp.on(AdvancementCommand::Train { rank_id: rank }),
                ),
                Purchase::Points(action) => {
                    ClientCommand::Purchase(stamp.on(PurchaseCommand::Points { action }))
                }
            })
            .is_ok()
        {
            self.submitted = Some(Submitted {
                key,
                at: Instant::now(),
                previous_result: world
                    .point_purchases()
                    .outcome
                    .as_ref()
                    .map(|(revision, _)| *revision),
            });
        }
    }

    fn reconcile(&mut self, world: &ClientWorld) {
        let Some(submitted) = self.submitted.as_ref() else {
            return;
        };
        let key = submitted.key;
        if world.session_id() != Some(key.session) {
            self.submitted = None;
            return;
        }
        let result = match key.purchase {
            Purchase::Aa { rank, .. } => world
                .alternate_advancement()
                .selections()
                .filter(|received| received.iter().any(|entry| entry.id == rank))
                .map(|_| "Trained rank received from the server.".to_owned()),
            Purchase::Points(action) => world
                .point_purchases()
                .outcome
                .as_ref()
                .filter(|(revision, _)| Some(*revision) != submitted.previous_result)
                .and_then(|(_, result)| point_result(action, result)),
        };
        if let Some(result) = result.or_else(|| {
            (submitted.at.elapsed() >= AA_WAIT)
                .then(|| "No matching result received. The purchase outcome is unknown.".to_owned())
        }) {
            self.submitted = None;
            self.feedback = Some((key.session, key.purchase.window(), result));
        }
    }
}

fn point_result(action: Action, result: &Update) -> Option<String> {
    match (action, result) {
        (
            Action::TrainLeadership { ability, rank, .. },
            Update::LeadershipRank {
                ability: received,
                rank: new_rank,
                ..
            },
        ) if ability == *received && rank.checked_add(1) == Some(*new_rank) => {
            Some("New leadership rank and remaining points received.".to_owned())
        }
        (Action::BuyAdventure { item, .. }, Update::AdventureReceived(received))
            if item == *received =>
        {
            Some("The selected item and matching new adventure point balance arrived.".to_owned())
        }
        (want, Update::Refused(received, reason)) if want == *received => Some(reason.clone()),
        (want, Update::NoAnswer(received)) if want == *received => {
            Some("No matching result received. The purchase outcome is unknown.".to_owned())
        }
        _ => None,
    }
}

/// Queues the native right-click request; the catalog response opens the window.
pub(super) fn open_adventure(
    world: &ClientWorld,
    outbox: &Outbox,
    merchant: u16,
) -> Result<(), &'static str> {
    outbox
        .post(world, |stamp| {
            ClientCommand::Purchase(stamp.on(PurchaseCommand::Points {
                action: Action::OpenAdventure { merchant },
            }))
        })
        .map_err(crate::outbox::Refusal::text)
}

#[allow(clippy::needless_pass_by_value)] // ECS system parameters.
pub(crate) fn input(
    clicks: crate::clicks::Clicks<OfferKey>,
    online: Res<OnlineState>,
    outbox: Res<Outbox>,
    options: Res<OptionsState>,
    shown: Res<Shown>,
    mut asked: ResMut<Asked>,
    mut purchases: ResMut<PurchaseState>,
) {
    let world = online.world();
    purchases.reconcile(world);
    if let Some(key) = purchases.asking {
        let question = Question::Purchase(key);
        let open = shown.displayed(key.purchase.window());
        if let Some(confirmed) = asked.answer(question) {
            purchases.asking = None;
            if confirmed && open {
                purchases.submit(world, &outbox, key);
            }
            return;
        }
        if !open || !current(world, key) {
            if asked.question() == Some(question) {
                asked.withdraw();
            }
            purchases.asking = None;
        }
    }
    if purchases.asking.is_some() || purchases.submitted.is_some() {
        return;
    }
    if let Some(&key) = clicks
        .iter()
        .find(|&&key| shown.displayed(key.purchase.window()) && current(world, key))
    {
        if options.on(key.purchase.toggle()) {
            purchases.submit(world, &outbox, key);
        } else if asked.ask(Question::Purchase(key)) {
            purchases.asking = Some(key);
        }
    }
}

#[allow(clippy::needless_pass_by_value)] // ECS system parameters.
pub(crate) fn window(
    mut commands: Commands,
    online: Res<OnlineState>,
    mut shown: ResMut<Shown>,
    mut state: ResMut<PurchaseState>,
    escape: Option<Res<crate::escape::Escape>>,
    frames: Query<(Entity, &Frame)>,
) {
    let world = online.world();
    let catalog = world.session_id().zip(
        world
            .point_purchases()
            .catalog
            .as_ref()
            .map(|catalog| catalog.revision),
    );
    if catalog.is_some() && catalog != state.shown_catalog {
        shown.open(WindowId::AdventureMerchant);
        state.shown_catalog = catalog;
    }
    if escape.as_deref() == Some(&crate::escape::Escape::Close(WindowId::AdventureMerchant)) {
        shown.close(WindowId::AdventureMerchant);
    }
    for window in WINDOWS {
        let supported = available(world, window);
        shown.available(window, supported);
        if !supported || (window == WindowId::AdventureMerchant && catalog.is_none()) {
            shown.close(window);
        }
        let existing = frames.iter().find(|(_, frame)| frame.0 == window);
        if !shown.displayed(window) {
            if let Some((entity, _)) = existing {
                commands.entity(entity).despawn();
            }
        } else if existing.is_none() {
            frame(&mut commands, window);
        }
    }
}

fn frame(commands: &mut Commands, window: WindowId) {
    let frame = windows::frame(
        commands,
        window,
        Node {
            width: px(390),
            height: px(340),
            ..default()
        },
    );
    commands
        .entity(frame)
        .insert(Frame(window))
        .with_children(|frame| {
            frame.spawn((
                List {
                    window,
                    drawn: None,
                },
                windows::KeepsPress,
                windows::pointer::TakesWheel,
                ScrollPosition::default(),
                Node {
                    overflow: Overflow::scroll_y(),
                    flex_direction: FlexDirection::Column,
                    ..crate::skinned::at(8.0, 28.0, 374.0, 304.0)
                },
                BackgroundColor(theme::INSET),
            ));
        });
}

fn leadership_name(ability: u8) -> &'static str {
    match ability {
        0 | 16 => "Mark NPC",
        1 | 17 => "NPC Health",
        2 | 18 => "Delegate Main Assist",
        4 | 20 => "Delegate Mark NPC",
        6 => "Inspect Buffs",
        8 | 23 => "Spell Awareness",
        9 | 24 => "Offense Enhancement",
        10 | 25 => "Mana Enhancement",
        11 | 26 => "Health Enhancement",
        12 | 27 => "Health Regeneration",
        13 | 28 => "Find Path to PC",
        14 | 29 => "Health of Target's Target",
        _ => "Leadership ability",
    }
}

fn display(
    world: &ClientWorld,
    window: WindowId,
    titles: &Titles,
    session: u64,
) -> (String, Vec<Offer>) {
    let points = world.point_purchases();
    let entry = |purchase, name, cost| Offer {
        key: OfferKey { session, purchase },
        name,
        cost,
    };
    match window {
        WindowId::AlternateAdvancement => {
            let aa = world.alternate_advancement();
            let caption = aa.unspent().map_or_else(
                || "Waiting for ability points.".to_owned(),
                |points| format!("Ability points: {points}"),
            );
            let offers = aa
                .trainable()
                .map(|rank| {
                    entry(
                        Purchase::Aa {
                            rank: rank.id,
                            cost: rank.cost,
                        },
                        titles.aa(rank),
                        rank.cost,
                    )
                })
                .collect();
            (caption, offers)
        }
        WindowId::AdventureMerchant => {
            let caption = points.adventure.map_or_else(
                || "Waiting for adventure points.".to_owned(),
                |points| format!("Adventure points: {}", points.0[0]),
            );
            let offers = points
                .catalog
                .iter()
                .flat_map(|catalog| {
                    catalog.offers.iter().map(move |offer| {
                        entry(
                            Purchase::Points(Action::BuyAdventure {
                                merchant: catalog.merchant,
                                revision: catalog.revision,
                                item: offer.item,
                                cost: offer.cost,
                            }),
                            offer.name.clone(),
                            offer.cost,
                        )
                    })
                })
                .collect();
            (caption, offers)
        }
        WindowId::Leadership => {
            let caption = points.leadership_points.map_or_else(
                || "Waiting for leadership points.".to_owned(),
                |[group, raid]| format!("Group points: {group} · Raid points: {raid}"),
            );
            let offers = points
                .leadership
                .into_iter()
                .flat_map(|ranks| {
                    (0_u8..32).filter_map(move |ability| {
                        let rank = ranks[usize::from(ability)];
                        let cost = leadership_cost(ability, rank)?;
                        if !leadership_prerequisite(ability, &ranks) {
                            return None;
                        }
                        let kind = if ability < 16 { "Group" } else { "Raid" };
                        let name =
                            format!("{kind} · {} · Rank {}", leadership_name(ability), rank + 1);
                        Some(entry(
                            Purchase::Points(Action::TrainLeadership {
                                ability,
                                rank,
                                cost,
                            }),
                            name,
                            u32::from(cost),
                        ))
                    })
                })
                .collect();
            (caption, offers)
        }
        _ => (String::new(), Vec::new()),
    }
}

#[allow(clippy::needless_pass_by_value)] // ECS system parameters.
pub(crate) fn fill(
    mut commands: Commands,
    online: Res<OnlineState>,
    titles: Option<Res<Titles>>,
    state: Res<PurchaseState>,
    mut lists: Query<(Entity, &mut List, Option<&Children>)>,
) {
    let world = online.world();
    let Some(session) = world.session_id() else {
        return;
    };
    let fallback = Titles::default();
    let titles = titles.as_deref().unwrap_or(&fallback);
    for (entity, mut list, children) in &mut lists {
        let mut projection = display(world, list.window, titles, session);
        if state
            .submitted
            .as_ref()
            .is_some_and(|submitted| submitted.key.purchase.window() == list.window)
        {
            projection.0.push_str("\nWaiting for the server.");
        }
        if let Some((_, _, words)) = state
            .feedback
            .as_ref()
            .filter(|(visit, window, _)| *visit == session && *window == list.window)
        {
            projection.0.push('\n');
            projection.0.push_str(words);
        }
        if list.drawn.as_ref() == Some(&projection) {
            continue;
        }
        for child in children.into_iter().flatten() {
            commands.entity(*child).despawn();
        }
        commands.spawn((
            ChildOf(entity),
            theme::text(projection.0.clone(), Size::Small, theme::INK_BRIGHT),
        ));
        for offer in &projection.1 {
            row(&mut commands, entity, offer);
        }
        list.drawn = Some(projection);
    }
}

fn row(commands: &mut Commands, entity: Entity, offer: &Offer) {
    let caption = format!("{} · {} points", offer.name, offer.cost);
    commands
        .spawn((
            ChildOf(entity),
            Button,
            offer.key,
            Node {
                height: px(23),
                flex_shrink: 0.0,
                align_items: AlignItems::Center,
                padding: UiRect::horizontal(px(4)),
                ..default()
            },
            BackgroundColor(Color::NONE),
        ))
        .with_children(|row| {
            row.spawn(theme::text(caption, Size::Small, theme::INK_BRIGHT));
        });
}

/// The purchase windows' state, without their systems.
pub(crate) fn state(app: &mut App) {
    app.init_resource::<PurchaseState>();
}

/// Registers the purchase windows: their frames, and what they list. Their
/// presses share the ability picker's, so they keep their place in the
/// frame's listing.
pub(crate) struct PurchasesPlugin;

impl Plugin for PurchasesPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            (
                window.in_set(crate::Slot::Frames),
                fill.in_set(crate::Slot::Fill),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::online::testing;
    use eq_client_core::{
        WorldEvent,
        options::Options,
        stamp::{Stamp, Stamped},
    };
    use eq_client_core::{purchases::PurchaseAnswer, stamp::Admitted};
    use std::sync::mpsc::{self, Receiver, TryRecvError};

    fn fixture(fast: bool) -> (App, Receiver<ClientCommand>, Entity) {
        let mut online = OnlineState::new(true);
        testing::admit(&mut online, 9, testing::player(7));
        testing::news(
            &mut online,
            [
                WorldEvent::PurchaseAnswer(Admitted {
                    session_id: 9,
                    event: PurchaseAnswer::Points {
                        update: Update::LeadershipRanks(Some([0; 32])),
                    },
                }),
                WorldEvent::PurchaseAnswer(Admitted {
                    session_id: 9,
                    event: PurchaseAnswer::Points {
                        update: Update::LeadershipPoints(Some([5, 10])),
                    },
                }),
            ],
        );
        let (queue, commands) = mpsc::sync_channel(4);
        let mut app = App::new();
        let mut shown = Shown::default();
        shown.open(WindowId::Leadership);
        app.insert_resource(online)
            .insert_resource(Outbox::new(Some(queue)))
            .insert_resource(shown)
            .insert_resource(OptionsState::new(&Options {
                fast_leadership_purchase: fast,
                ..Options::default()
            }))
            .init_resource::<Asked>()
            .init_resource::<PurchaseState>()
            .add_systems(Update, input);
        crate::clicks::testing::install(&mut app);
        let offer = app
            .world_mut()
            .spawn((
                Button,
                OfferKey {
                    session: 9,
                    purchase: Purchase::Points(Action::TrainLeadership {
                        ability: 0,
                        rank: 0,
                        cost: 1,
                    }),
                },
            ))
            .id();
        (app, commands, offer)
    }

    fn assert_leadership_command(received: &Result<ClientCommand, TryRecvError>) {
        assert!(matches!(
            received,
            Ok(ClientCommand::Purchase(Stamped {
                stamp: Stamp { session_id: 9, .. },
                command: PurchaseCommand::Points {
                    action: Action::TrainLeadership {
                        ability: 0,
                        rank: 0,
                        cost: 1
                    }
                }
            }))
        ));
    }

    #[test]
    fn leadership_purchase_confirm_cancel_and_fast_share_the_current_offer() {
        let (mut app, commands, offer) = fixture(false);
        crate::clicks::testing::click(&mut app, offer);
        assert!(matches!(commands.try_recv(), Err(TryRecvError::Empty)));
        assert!(matches!(
            app.world().resource::<Asked>().question(),
            Some(Question::Purchase(_))
        ));
        app.world_mut().resource_mut::<Asked>().give(false);
        app.update();
        assert!(matches!(commands.try_recv(), Err(TryRecvError::Empty)));
        crate::clicks::testing::click(&mut app, offer);
        app.world_mut().resource_mut::<Asked>().give(true);
        app.update();
        assert_leadership_command(&commands.try_recv());
        crate::clicks::testing::click(&mut app, offer);
        assert!(matches!(commands.try_recv(), Err(TryRecvError::Empty)));

        let (mut app, commands, offer) = fixture(true);
        crate::clicks::testing::click(&mut app, offer);
        assert_eq!(app.world().resource::<Asked>().question(), None);
        assert_leadership_command(&commands.try_recv());
    }

    #[test]
    fn a_confirmation_cannot_train_an_already_updated_rank() {
        let (mut app, commands, offer) = fixture(false);
        crate::clicks::testing::click(&mut app, offer);
        testing::news(
            &mut app.world_mut().resource_mut::<OnlineState>(),
            [WorldEvent::PurchaseAnswer(Admitted {
                session_id: 9,
                event: PurchaseAnswer::Points {
                    update: Update::LeadershipRank {
                        ability: 0,
                        rank: 1,
                        remaining: 4,
                    },
                },
            })],
        );
        app.world_mut().resource_mut::<Asked>().give(true);
        app.update();
        assert!(matches!(commands.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn fast_flags_default_off_and_persist_independently() {
        let defaults = Options::default();
        let toggles = [
            Toggle::FastAaPurchase,
            Toggle::FastAdventurePurchase,
            Toggle::FastLeadershipPurchase,
        ];
        assert!(toggles.into_iter().all(|toggle| !defaults.get(toggle)));
        for toggle in toggles {
            let settings = Options::read(&format!("{}=true", toggle.key()), defaults);
            let restored = Options::read(&settings.text(), defaults);
            for candidate in toggles {
                assert_eq!(restored.get(candidate), candidate == toggle);
            }
        }
    }
}
