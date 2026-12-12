//! The questions that wait for the player's consent: a resurrection, a
//! translocate, sacrifice and a duel, with the session's last word on one it closed
//! and the last one it refused to answer. [`Consents`] owns them.
use crate::{
    confirmations::{
        ConsentClosure, ConsentId, ConsentKind, ConsentOffer, SacrificeOffer, TranslocateOffer,
    },
    resurrection::ResurrectionOffer,
    socials::DuelQuestion,
};

/// The name is frozen when the question arrives, as Titanium formats 9054
/// at 0x453062. Later despawn/ID reuse cannot rename the question.
struct SacrificeQuestion {
    consent: ConsentOffer<SacrificeOffer>,
    caster: Option<String>,
}

/// What the world keeps of the questions that wait for the player's consent.
#[derive(Default)]
pub(super) struct Consents {
    /// The resurrection offered and not yet answered.
    resurrection: Option<ConsentOffer<ResurrectionOffer>>,
    /// The translocate offered and not yet answered.
    translocate: Option<ConsentOffer<TranslocateOffer>>,
    /// The session-owned sacrifice question waiting for an explicit answer.
    sacrifice: Option<SacrificeQuestion>,
    /// The challenge to a duel waiting for the player's answer.
    duel: Option<DuelQuestion>,
    /// The session's last reported disposition of a consent prompt.
    last_close: Option<(ConsentId, ConsentClosure)>,
    /// The offer of the last refusal received in the current admission.
    last_refusal: Option<ConsentId>,
}

impl Consents {
    /// The resurrection offered and not yet answered.
    pub(super) const fn resurrection(&self) -> Option<&ConsentOffer<ResurrectionOffer>> {
        self.resurrection.as_ref()
    }

    /// The translocate offered and not yet answered.
    pub(super) const fn translocate(&self) -> Option<&ConsentOffer<TranslocateOffer>> {
        self.translocate.as_ref()
    }

    /// The sacrifice offered and not yet answered.
    pub(super) const fn sacrifice(&self) -> Option<&ConsentOffer<SacrificeOffer>> {
        match self.sacrifice.as_ref() {
            Some(question) => Some(&question.consent),
            None => None,
        }
    }

    /// The caster name observed when this question arrived, if known then.
    pub(super) fn sacrifice_caster(&self) -> Option<&str> {
        self.sacrifice
            .as_ref()
            .and_then(|question| question.caster.as_deref())
    }

    /// The challenge to a duel waiting for the player's answer.
    pub(super) const fn duel(&self) -> Option<&DuelQuestion> {
        self.duel.as_ref()
    }

    /// The session's last reported disposition of a consent prompt.
    pub(super) const fn last_close(&self) -> Option<(ConsentId, ConsentClosure)> {
        self.last_close
    }

    /// The offer of the last refusal received in the current admission.
    pub(super) const fn last_refusal(&self) -> Option<ConsentId> {
        self.last_refusal
    }

    /// A resurrection was offered.
    pub(super) fn offer_resurrection(&mut self, offer: &ConsentOffer<ResurrectionOffer>) {
        self.resurrection = Some(offer.clone());
    }

    /// A translocate was offered.
    pub(super) fn offer_translocate(&mut self, offer: &ConsentOffer<TranslocateOffer>) {
        self.translocate = Some(offer.clone());
    }

    /// The session issued an answerable sacrifice question.
    pub(super) fn offer_sacrifice(
        &mut self,
        offer: &ConsentOffer<SacrificeOffer>,
        caster: Option<String>,
    ) {
        if self
            .sacrifice
            .as_ref()
            .is_some_and(|current| current.consent.id == offer.id)
        {
            return;
        }
        self.sacrifice = Some(SacrificeQuestion {
            consent: offer.clone(),
            caster,
        });
    }

    /// The player was challenged to a duel.
    pub(super) const fn challenge(&mut self, question: DuelQuestion) {
        self.duel = Some(question);
    }

    /// Dismisses the exact question named, and no later one of its kind.
    pub(super) fn dismiss(&mut self, id: ConsentId) {
        match id.kind {
            ConsentKind::Resurrection => {
                let _ = self.resurrection.take_if(|current| current.id == id);
            }
            ConsentKind::Translocate => {
                let _ = self.translocate.take_if(|current| current.id == id);
            }
            ConsentKind::Sacrifice => {
                let _ = self.sacrifice.take_if(|current| current.consent.id == id);
            }
            ConsentKind::Duel => {
                let _ = self.duel.take_if(|current| current.id == id);
            }
        }
    }

    /// The session closed a question: it is dismissed, and its closing kept.
    pub(super) fn closed(&mut self, id: ConsentId, closure: ConsentClosure) {
        self.dismiss(id);
        self.last_close = Some((id, closure));
    }

    /// The session refused to answer an offer.
    pub(super) const fn refused(&mut self, offer_id: ConsentId) {
        self.last_refusal = Some(offer_id);
    }

    /// A reset withdraws every question that waits.
    pub(super) fn withdraw(&mut self) {
        self.resurrection = None;
        self.translocate = None;
        self.sacrifice = None;
        self.duel = None;
    }

    /// A new admission forgets the last refusal.
    pub(super) const fn forget_refusal(&mut self) {
        self.last_refusal = None;
    }
}
