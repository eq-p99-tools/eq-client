//! The answers to the player's own requests that arrive under a session
//! admission, one function per feature. The reducer hands each group here
//! whole; its function checks the admission once and then reads the answer,
//! so an answer to an earlier admission changes nothing and is marked
//! ignored.
use super::{Changes, ClientWorld, Notice};
use eq_network_game::abilities::AbilityAnswer;
use eq_network_game::alternate_advancement::AdvancementAnswer;
use eq_network_game::books::ReadAnswer;
use eq_network_game::chat::ChatAnswer;
use eq_network_game::combat::CombatAnswer;
use eq_network_game::corpses::CorpseAnswer;
use eq_network_game::disciplines::DisciplineAnswer;
use eq_network_game::exchange::TradeAnswer;
use eq_network_game::food::FoodAnswer;
use eq_network_game::group::GroupAnswer;
use eq_network_game::guild::GuildAnswer;
use eq_network_game::knights::KnightAnswer;
use eq_network_game::listing::ListingAnswer;
use eq_network_game::merchant::MerchantAnswer;
use eq_network_game::pets::PetAnswer;
use eq_network_game::poisons::PoisoningAnswer;
use eq_network_game::purchases::PurchaseAnswer;
use eq_network_game::reports::ReportAnswer;
use eq_network_game::socials::SocialAnswer;
use eq_network_game::stamp::Admitted;
use eq_network_game::tradeskills::CombineAnswer;
use eq_network_game::training::TrainingAnswer;
use std::time::Instant;

impl ClientWorld {
    /// The answer a group carries, when its admission is the current one.
    /// An answer to another admission is marked ignored.
    fn admitted<'a, E>(&self, answer: &'a Admitted<E>, news: &mut Changes) -> Option<&'a E> {
        if self.session_id == Some(answer.session_id) {
            Some(&answer.event)
        } else {
            news.ignored = true;
            None
        }
    }

    /// What became of a report to the staff (6.511).
    pub(super) fn report_answer(&self, answer: &Admitted<ReportAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            ReportAnswer::Sent { report } => {
                news.notices.push(Notice::ReportSent(*report));
            }
            ReportAnswer::Refused { reason, .. } => {
                news.notices.push(Notice::ReportRefused {
                    reason: reason.clone(),
                });
            }
        }
    }

    /// A line of chat or a channel request the session held back.
    pub(super) fn chat_answer(&self, answer: &Admitted<ChatAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            // The session's chat pace held a line (6.523).
            ChatAnswer::Refused { reason } => {
                news.notices.push(Notice::ChatRefused {
                    reason: reason.clone(),
                });
            }
            ChatAnswer::ChannelRefused { reason } => {
                news.notices.push(Notice::ChannelRefused {
                    reason: reason.clone(),
                });
            }
        }
    }

    /// What became of a change to the player's own listing.
    pub(super) fn listing_answer(&mut self, answer: &Admitted<ListingAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            ListingAnswer::Set { change } => self.listing_set(*change, news),
            ListingAnswer::Requested { change } => {
                news.notices.push(Notice::ListingRequested(*change));
            }
            ListingAnswer::Refused { reason, string_id } => {
                news.notices.push(Notice::ListingRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
        }
    }

    /// What became of a corpse request.
    pub(super) fn corpse_answer(&mut self, answer: &Admitted<CorpseAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            CorpseAnswer::AutoConsentSent { audience, enabled } => {
                self.requested_auto_consent[audience.index()] = Some(*enabled);
                news.notices.push(Notice::CorpseAutoConsentRequested {
                    audience: *audience,
                    enabled: *enabled,
                });
            }
            CorpseAnswer::Refused { reason, string_id } => {
                news.notices.push(Notice::CorpseRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
        }
    }

    /// The player's own pet, and a pet command the session refused.
    pub(super) fn pet_answer(&mut self, answer: &Admitted<PetAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            PetAnswer::Own { pet } => {
                self.zone.set_own_pet(*pet);
            }
            PetAnswer::Refused { reason, string_id } => {
                news.notices.push(Notice::PetRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
        }
    }

    /// The wait before a poison is applied, and its refusal.
    pub(super) fn poisoning_answer(&self, answer: &Admitted<PoisoningAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            PoisoningAnswer::Refused { reason, string_id } => {
                news.notices.push(Notice::ApplyPoisonRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
            // The wait the session runs before it sends (read R49-1).
            PoisoningAnswer::Started { string_id, .. } => {
                news.notices.push(Notice::PoisonStarted {
                    string_id: *string_id,
                });
            }
            PoisoningAnswer::Interrupted { string_id } => {
                news.notices.push(Notice::PoisonInterrupted {
                    string_id: *string_id,
                });
            }
        }
    }

    /// The player's alternate advancement, and a request the session refused.
    pub(super) fn advancement_answer(
        &mut self,
        answer: &Admitted<AdvancementAnswer>,
        news: &mut Changes,
    ) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            AdvancementAnswer::Updated { updates } => {
                // RoF2 sends no AA facts yet; the session reads Titanium's
                // and EQMac's (checklist 6.565).
                let read = match self.generation {
                    crate::GameDialect::Titanium | crate::GameDialect::EqMac => true,
                    crate::GameDialect::Rof2 => false,
                };
                if read && !self.ended && self.player.is_some() {
                    for update in updates {
                        self.alternate_advancement.apply(update);
                    }
                } else {
                    news.ignored = true;
                }
            }
            AdvancementAnswer::Refused { reason, refusal } => {
                news.notices.push(Notice::AlternateAdvancementRefused {
                    reason: reason.clone(),
                    refusal: *refusal,
                });
            }
        }
    }

    /// A combine the session refused.
    pub(super) fn combine_answer(&self, answer: &Admitted<CombineAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            CombineAnswer::Refused { reason, string_id } => {
                news.notices.push(Notice::CombineRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
        }
    }

    /// Food or drink the session refused.
    pub(super) fn food_answer(&self, answer: &Admitted<FoodAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            FoodAnswer::Refused { reason, string_id } => {
                news.notices.push(Notice::ConsumeRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
        }
    }

    /// A group request the session refused.
    pub(super) fn group_answer(&self, answer: &Admitted<GroupAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            GroupAnswer::Refused { reason, string_id } => {
                news.notices.push(Notice::GroupRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
        }
    }

    /// A guild request the session refused.
    pub(super) fn guild_answer(&mut self, answer: &Admitted<GuildAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            GuildAnswer::Refused { reason, string_id } => {
                self.guild_refusal.0 = self.guild_refusal.0.wrapping_add(1);
                self.guild_refusal.1.clone_from(reason);
                news.notices.push(Notice::GuildRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
        }
    }

    /// A book or note the session refused to open.
    pub(super) fn read_answer(&self, answer: &Admitted<ReadAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            ReadAnswer::Refused { reason } => {
                news.notices.push(Notice::ReadRefused(reason.clone()));
            }
        }
    }

    /// A social the session refused.
    pub(super) fn social_answer(&self, answer: &Admitted<SocialAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            SocialAnswer::Refused { reason, string_id } => {
                news.notices.push(Notice::SocialRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                });
            }
        }
    }

    /// Training the session refused.
    pub(super) fn training_answer(&self, answer: &Admitted<TrainingAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            TrainingAnswer::Refused {
                reason,
                string_id,
                arguments,
            } => {
                // The coin line (0x2f21) names the guildmaster, shown
                // as the program shows a spawn's name.
                let arguments = if *string_id == Some(0x2f21) {
                    arguments
                        .iter()
                        .map(|name| crate::entities::display_name(name))
                        .collect()
                } else {
                    arguments.clone()
                };
                news.notices.push(Notice::TrainingRefused {
                    reason: reason.clone(),
                    string_id: *string_id,
                    arguments,
                    common_alternate: self
                        .language_zero_selector
                        .map(crate::rules::LanguageZeroSelector::alternate_name),
                });
            }
        }
    }

    /// When the knight's ability is ready again.
    pub(super) fn knight_answer(
        &mut self,
        answer: &Admitted<KnightAnswer>,
        news: &mut Changes,
        now: Instant,
    ) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            KnightAnswer::Reuse { remaining, source } => {
                if let Some(ready) = now.checked_add(*remaining) {
                    self.casting.knight_ready = Some((ready, *source));
                }
            }
        }
    }

    /// The discipline the session admits as running.
    pub(super) fn discipline_answer(
        &mut self,
        answer: &Admitted<DisciplineAnswer>,
        news: &mut Changes,
    ) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            DisciplineAnswer::Admission { state } => {
                self.casting.active_discipline = *state;
            }
        }
    }

    /// What became of an attack request.
    pub(super) fn combat_answer(&self, answer: &Admitted<CombatAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            // Submission does not change authoritative world state. The
            // renderer's toggle remains a local intention; server results
            // arrive independently as consideration, damage and animation.
            CombatAnswer::Request { status, .. } => {
                if let crate::combat::CombatRequestStatus::Refused(reason) = status {
                    news.notices.push(Notice::CombatRefused(reason.clone()));
                }
            }
        }
    }

    /// A merchant that would not trade, and a trade with no established
    /// outcome; belongings stay unchanged.
    pub(super) fn merchant_answer(&self, answer: &Admitted<MerchantAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        news.notices.push(match event {
            MerchantAnswer::Refused { reason } => Notice::TradeRefused(reason.clone()),
            MerchantAnswer::Unanswered { reason } => Notice::MerchantUnanswered(reason.clone()),
        });
    }

    /// The request to trade was not sent, or nobody answered it.
    pub(super) fn trade_answer(&mut self, answer: &Admitted<TradeAnswer>, news: &mut Changes) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            TradeAnswer::Refused { reason } => {
                self.zone.trade.exchange = None;
                news.trade = true;
                news.notices.push(Notice::GiveRefused(reason.clone()));
            }
        }
    }

    /// An ability the session used, and one it refused: in its words, and
    /// the official client's string with what it names where it has one.
    pub(super) fn ability_answer(
        &mut self,
        answer: &Admitted<AbilityAnswer>,
        now: Instant,
        news: &mut Changes,
    ) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            AbilityAnswer::Used {
                ability,
                ready_in,
                string_id,
            } => self.ability_used((*ability, *ready_in, *string_id), now, news),
            AbilityAnswer::Refused {
                reason,
                string_id,
                arguments,
            } => news.notices.push(Notice::AbilityRefused {
                reason: reason.clone(),
                string_id: *string_id,
                arguments: arguments.clone(),
            }),
        }
    }

    /// What became of a purchase with adventure or leadership points.
    pub(super) fn purchase_answer(
        &mut self,
        answer: &Admitted<PurchaseAnswer>,
        news: &mut Changes,
    ) {
        let Some(event) = self.admitted(answer, news) else {
            return;
        };
        match event {
            PurchaseAnswer::Points { update } => {
                if let crate::purchases::Update::Refused(_, reason) = update {
                    news.notices
                        .push(Notice::PointPurchaseRefused(reason.clone()));
                }
                if let crate::purchases::Update::NoAnswer(
                    crate::purchases::Action::OpenAdventure { .. },
                ) = update
                {
                    news.notices.push(Notice::PointPurchaseRefused(
                        "No adventure merchant list arrived.".to_owned(),
                    ));
                }
                self.point_purchases.apply(update.clone());
            }
        }
    }
}
