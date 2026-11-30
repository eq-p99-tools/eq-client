//! Admission-scoped stock Titanium point-purchase facts.
pub use eq_network_game::purchases::{
    ADVENTURE_MERCHANT_CLASS, Action, AdventureCatalog, AdventureOffer, AdventurePoints,
    PurchaseAnswer, PurchaseCommand, Update, leadership_cost, leadership_prerequisite,
};

/// Point balances, offers, ranks and outcomes for the active admission.
#[derive(Default)]
pub struct State {
    /// The total and per-theme adventure balances.
    pub adventure: Option<AdventurePoints>,
    /// The current worker-correlated adventure catalog.
    pub catalog: Option<AdventureCatalog>,
    /// Complete received leadership rank table.
    pub leadership: Option<[u8; 32]>,
    /// The unspent group and raid point pools.
    pub leadership_points: Option<[u32; 2]>,
    /// A worker outcome or explicitly unanswered attempt.
    pub outcome: Option<(u64, Update)>,
    revision: u64,
}

impl State {
    pub(crate) fn apply(&mut self, update: Update) {
        match update {
            Update::AdventurePoints(points) => self.adventure = points,
            Update::AdventureCatalog(catalog) => self.catalog = catalog,
            Update::LeadershipRanks(ranks) => self.leadership = ranks,
            Update::LeadershipPoints(points) => self.leadership_points = points,
            Update::LeadershipRank {
                ability,
                rank,
                remaining,
            } => {
                if ability >= 32 {
                    return;
                }
                if let Some(ranks) = &mut self.leadership {
                    ranks[usize::from(ability)] = rank;
                }
                if let Some(points) = &mut self.leadership_points {
                    points[usize::from(ability / 16)] = remaining;
                }
                self.outcome(update);
            }
            Update::AdventureReceived(_) | Update::NoAnswer(_) | Update::Refused(..) => {
                self.outcome(update);
            }
        }
    }

    fn outcome(&mut self, update: Update) {
        self.revision = self.revision.wrapping_add(1);
        self.outcome = Some((self.revision, update));
    }
}
