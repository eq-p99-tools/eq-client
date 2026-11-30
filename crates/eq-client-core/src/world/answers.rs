//! The answers to the player's own requests that arrive under a session
//! admission, one function per feature. The reducer hands each group here
//! whole; its function checks the admission once and then reads the answer,
//! so an answer to an earlier admission changes nothing and is marked
//! ignored.
use super::{
    Changes, ClientWorld, MotionGrant, Notice, OwnDeath, Party, Reply, Reset, STUN_SAVED_COLOUR,
    SpellCatalog,
};
use eq_network_game::abilities::AbilityAnswer;
use eq_network_game::alternate_advancement::AdvancementAnswer;
use eq_network_game::boats::BoatAnswer;
use eq_network_game::books::ReadAnswer;
use eq_network_game::chat::ChatAnswer;
use eq_network_game::combat::CombatAnswer;
use eq_network_game::control::ControlAnswer;
use eq_network_game::corpses::CorpseAnswer;
use eq_network_game::disciplines::DisciplineAnswer;
use eq_network_game::doors::DoorAnswer;
use eq_network_game::exchange::TradeAnswer;
use eq_network_game::food::FoodAnswer;
use eq_network_game::group::GroupAnswer;
use eq_network_game::guild::GuildAnswer;
use eq_network_game::hazards::HazardAnswer;
use eq_network_game::inspection::InspectionAnswer;
use eq_network_game::inventory::InventoryAnswer;
use eq_network_game::knights::KnightAnswer;
use eq_network_game::listing::ListingAnswer;
use eq_network_game::loot::LootAnswer;
use eq_network_game::merchant::MerchantAnswer;
use eq_network_game::money::CoinAnswer;
use eq_network_game::movement::MotionAnswer;
use eq_network_game::objects::ObjectAnswer;
use eq_network_game::pets::PetAnswer;
use eq_network_game::poisons::PoisoningAnswer;
use eq_network_game::popups::PopupAnswer;
use eq_network_game::purchases::PurchaseAnswer;
use eq_network_game::reports::ReportAnswer;
use eq_network_game::socials::SocialAnswer;
use eq_network_game::spells::CastAnswer;
use eq_network_game::stamp::Admitted;
use eq_network_game::targets::TargetAnswer;
use eq_network_game::tradeskills::CombineAnswer;
use eq_network_game::training::TrainingAnswer;
use eq_network_game::vision::SightAnswer;
use eq_network_game::zoning::ZoningAnswer;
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

/// The groups whose answers do not share one rule: each answer keeps the
/// check it had in the reducer.
impl ClientWorld {
    /// The liquid hazard clock the session keeps, and a hazard it reported.
    pub(super) fn hazard_answer(&mut self, answer: &Admitted<HazardAnswer>, news: &mut Changes) {
        let Admitted { session_id, event } = answer;
        match event {
            HazardAnswer::LiquidRevision { revision } => {
                if self.session_id == Some(*session_id) {
                    self.liquid_hazards.revision = Some(*revision);
                }
            }
            HazardAnswer::Reported {
                hazard,
                amount,
                record,
            } => {
                self.hazard_reported(*session_id, *hazard, *amount, *record, news);
            }
        }
    }

    /// What the session knows of a stun or of unconsciousness holding the player.
    pub(super) fn control_answer(&mut self, answer: &Admitted<ControlAnswer>, news: &mut Changes) {
        let Admitted { session_id, event } = answer;
        match event {
            ControlAnswer::Stun { revision, state } => {
                self.project_stun(*session_id, *revision, *state, news);
            }
            ControlAnswer::Unconscious {
                revision,
                unconscious,
                basis,
            } => {
                self.project_unconscious(*session_id, *revision, *unconscious, *basis, news);
            }
            // The program's own stun roll was saved by a stun resist (read
            // R49-50; 6.646): its line, in colour 10.
            ControlAnswer::StunSaved { string_id } => {
                if self.accepts_reply(*session_id) && self.death.is_none() {
                    news.notices.push(Notice::ServerString {
                        id: *string_id,
                        arguments: Vec::new(),
                        message_type: Some(STUN_SAVED_COLOUR),
                    });
                } else {
                    news.ignored = true;
                }
            }
        }
    }

    /// A popup the session closed.
    pub(super) fn popup_answer(&mut self, answer: &Admitted<PopupAnswer>) {
        let Admitted { session_id, event } = answer;
        match event {
            PopupAnswer::Closed { serial } => {
                if self.accepts_reply(*session_id)
                    && self
                        .popup
                        .as_ref()
                        .is_some_and(|offer| offer.serial == *serial)
                {
                    self.popup = None;
                }
            }
        }
    }

    /// Another player inspecting the player, and an inspection the session refused.
    pub(super) fn inspection_answer(
        &mut self,
        answer: &Admitted<InspectionAnswer>,
        news: &mut Changes,
    ) {
        let Admitted { session_id, event } = answer;
        match event {
            // Another player looked at the player, on the Mac era (line
            // 0x57c, %1 their name; always shown, the program's option for
            // it being unread: 6.621). The words are ours where the
            // installation lacks the line.
            InspectionAnswer::InspectedBy {
                name, string_id, ..
            } => {
                if self.accepts_reply(*session_id) {
                    let name = crate::entities::display_name(name);
                    news.notices.push(Notice::ProgramLine {
                        string_id: *string_id,
                        said: format!("{name} inspects you."),
                        arguments: vec![name],
                        lines: Vec::new(),
                    });
                } else {
                    news.ignored = true;
                }
            }
            InspectionAnswer::Refused { reason } => {
                if self.accepts_reply(*session_id) {
                    news.notices
                        .push(Notice::PlayerInspectionRefused(reason.clone()));
                }
            }
        }
    }

    /// The session's state of the boat the player steers, and an arrival aboard.
    pub(super) fn boat_answer(&mut self, answer: &Admitted<BoatAnswer>) {
        let Admitted { session_id, event } = answer;
        match event {
            BoatAnswer::ControlState { state } => {
                if self.accepts_reply(*session_id) {
                    self.zone.boat_control = *state;
                }
            }
            BoatAnswer::Arrival { arrival } => {
                if self.accepts_reply(*session_id) {
                    self.zone.arrival = Some(arrival.clone());
                }
            }
        }
    }

    /// What became of a loot request.
    pub(super) fn loot_answer(&mut self, answer: &Admitted<LootAnswer>, news: &mut Changes) {
        let Admitted { session_id, event } = answer;
        match event {
            LootAnswer::Request {
                created,
                request,
                status,
            } => {
                self.loot_request_result(*session_id, *created, *request, status, news);
            }
        }
    }

    /// The session's word on the player's target.
    pub(super) fn target_answer(&mut self, answer: &Admitted<TargetAnswer>, news: &mut Changes) {
        let Admitted { session_id, event } = answer;
        match event {
            TargetAnswer::Changed { request_id, state } => {
                self.target_updated(*session_id, *request_id, *state, true, news);
            }
            TargetAnswer::Sent { request_id, state } => {
                self.target_updated(*session_id, *request_id, *state, false, news);
            }
            TargetAnswer::Rejected {
                request_id,
                spawn_id,
                state,
                reason,
            } => {
                self.target_refused((*session_id, *request_id, *spawn_id), *state, reason, news);
            }
        }
    }

    /// What the player sees of the invisible.
    pub(super) fn sight_answer(&mut self, answer: &Admitted<SightAnswer>) {
        let Admitted { session_id, event } = answer;
        match event {
            SightAnswer::Observer { sees_invisible } => {
                if self.session_id == Some(*session_id) {
                    self.zone.sees_invisible = *sees_invisible;
                }
            }
        }
    }

    /// What became of a click on a door.
    pub(super) fn door_answer(&mut self, answer: &Admitted<DoorAnswer>, news: &mut Changes) {
        let Admitted { session_id, event } = answer;
        match event {
            DoorAnswer::Action {
                door_id,
                error,
                string_id,
            } => {
                self.door_used((*session_id, *door_id), (error.as_ref(), *string_id), news);
            }
        }
    }

    /// What became of a click on a ground object.
    pub(super) fn object_answer(&mut self, answer: &Admitted<ObjectAnswer>, news: &mut Changes) {
        let Admitted { session_id, event } = answer;
        match event {
            ObjectAnswer::Action { drop_id, error } => {
                self.object_refused((*session_id, *drop_id), error.as_ref(), news);
            }
        }
    }

    /// What became of an inventory move or an item use.
    pub(super) fn inventory_answer(
        &mut self,
        answer: &Admitted<InventoryAnswer>,
        news: &mut Changes,
    ) {
        let Admitted { session_id, event } = answer;
        match event {
            InventoryAnswer::Action {
                revision,
                sequence,
                update,
                error,
            } => {
                self.inventory_move_result(
                    (*session_id, *revision, *sequence),
                    update.as_ref(),
                    error.as_ref(),
                    news,
                );
            }
            InventoryAnswer::ItemUse {
                request_id,
                error,
                string_id,
            } => {
                self.item_used(
                    (*session_id, *request_id),
                    (error.as_ref(), *string_id),
                    news,
                );
            }
        }
    }

    /// What became of a coin move or of the auto-split setting.
    pub(super) fn coin_answer(&mut self, answer: &Admitted<CoinAnswer>, news: &mut Changes) {
        let Admitted { session_id, event } = answer;
        match event {
            CoinAnswer::PurseUncertain => {
                if self.accepts_reply(*session_id) {
                    self.wallet.purse = None;
                    news.trade = true;
                } else {
                    news.ignored = true;
                }
            }
            CoinAnswer::Refused { reason, string_id } => {
                self.coins_refused(*session_id, reason, *string_id, news);
            }
            CoinAnswer::AutoSplitSet { on } => {
                if self.session_id == Some(*session_id) {
                    self.auto_split = Some(*on);
                    news.notices.push(Notice::AutoSplit(*on));
                } else {
                    news.ignored = true;
                }
            }
        }
    }

    /// The session's answers about the player's own movement.
    pub(super) fn motion_answer(&mut self, answer: &Admitted<MotionAnswer>, news: &mut Changes) {
        let Admitted { session_id, event } = answer;
        match event {
            MotionAnswer::SpeedInputsRequired { revision } => {
                if self.session_id == Some(*session_id) {
                    self.speed_input_revision = Some(*revision);
                    self.accepted_speed_inputs = None;
                } else {
                    news.ignored = true;
                }
            }
            MotionAnswer::OptionsApplied {
                request_id,
                options,
            } => {
                if self.accepts_reply(*session_id) {
                    self.movement_options_result = Some((*request_id, Ok(*options)));
                } else {
                    news.ignored = true;
                }
            }
            MotionAnswer::OptionsRefused { request_id, reason } => {
                if self.accepts_reply(*session_id) {
                    self.movement_options_result = Some((*request_id, Err(reason.clone())));
                } else {
                    news.ignored = true;
                }
            }
            MotionAnswer::State {
                units_per_second,
                backward_units_per_second,
                walk_units_per_second,
                strafe_units_per_second,
                strafe_walk_units_per_second,
                swim_backward_units_per_second,
                swim,
                diagonal,
                falls,
                jump_factor,
            } => {
                self.grant_motion(
                    *session_id,
                    MotionGrant {
                        units_per_second: *units_per_second,
                        backward_units_per_second: *backward_units_per_second,
                        walk_units_per_second: *walk_units_per_second,
                        strafe_units_per_second: *strafe_units_per_second,
                        strafe_walk_units_per_second: *strafe_walk_units_per_second,
                        swim_backward_units_per_second: *swim_backward_units_per_second,
                        swim: *swim,
                        diagonal: *diagonal,
                        falls: *falls,
                        jump_factor: *jump_factor,
                    },
                    news,
                );
            }
            MotionAnswer::Sent {
                created,
                position,
                refused,
            } => {
                self.motion_sent(*session_id, *created, *position, refused.as_ref(), news);
            }
            MotionAnswer::Swim {
                position,
                created,
                basis,
            } => {
                if self.connected && self.session_id == Some(*session_id) && self.death.is_none() {
                    news.swim = Some((*position, *created, *basis));
                } else {
                    news.ignored = true;
                }
            }
            MotionAnswer::Refused { created, reason } => {
                if self.session_id == Some(*session_id) {
                    news.replies.push(Reply::MotionRefused {
                        created: *created,
                        reason: reason.clone(),
                    });
                } else {
                    news.ignored = true;
                }
            }
            // The client's line as the player goes over what they can carry
            // or comes back under it, once each way.
            MotionAnswer::Encumbrance { string_id, .. } => {
                if self.session_id == Some(*session_id) {
                    news.notices.push(Notice::ServerString {
                        id: *string_id,
                        arguments: Vec::new(),
                        message_type: None,
                    });
                } else {
                    news.ignored = true;
                }
            }
        }
    }

    /// The session's answers about the player's own casting and songs.
    pub(super) fn cast_answer(
        &mut self,
        answer: &Admitted<CastAnswer>,
        news: &mut Changes,
        now: Instant,
        spells: &dyn SpellCatalog,
    ) {
        let Admitted { session_id, event } = answer;
        match event {
            // A Bard's song stopped, with the program's line for the stop
            // (0x40f06d, read R49-21).
            CastAnswer::SongStopped {
                spell_id,
                string_id,
            } => {
                if self.accepts_reply(*session_id) {
                    // The stop also resets the gems' timers (6.542).
                    if let Some(player) = &self.player {
                        self.casting
                            .cooldowns
                            .song_stopped(&player.memorized_spells);
                        if let Some(clocks) = &mut self.casting.gem_clocks {
                            clocks.song_stopped(spells);
                        }
                    }
                    news.notices.push(Notice::SongStopped {
                        spell_id: *spell_id,
                        string_id: *string_id,
                    });
                } else {
                    news.ignored = true;
                }
            }
            CastAnswer::Pending { spell_id, gem } => {
                self.cast_pending(*session_id, *spell_id, *gem, now, news);
            }
            CastAnswer::RequestUnconfirmed { spell_id } => {
                self.cast_request_unconfirmed(*session_id, *spell_id, news);
            }
            CastAnswer::LateBegin { requested_spell } => {
                self.cast_late_begin(*session_id, *requested_spell, news);
            }
            // A superseded cast, or one the Titanium program's own hit roll
            // cleared locally (mode 1 of 0x40f8a0, read R49-50; 6.645 S2):
            // the bar drops, with no line.
            CastAnswer::Superseded { spell_id } | CastAnswer::Cleared { spell_id } => {
                news.ignored = !self.release_cast_hold(*session_id, *spell_id);
            }
            CastAnswer::Singing { spell_id } => {
                if self.accepts_reply(*session_id) {
                    self.casting.singing = *spell_id;
                } else {
                    news.ignored = true;
                }
            }
            CastAnswer::SongStopUnconfirmed { spell_id } => {
                self.song_stop_unconfirmed(*session_id, *spell_id, news);
            }
            CastAnswer::Rejected {
                spell_id,
                reason,
                string_id,
            } => {
                self.cast_refused((*session_id, *spell_id), (reason, *string_id), news);
            }
            CastAnswer::Memorization { progress } => {
                if self.accepts_reply(*session_id) {
                    self.memorization = *progress;
                } else {
                    news.ignored = true;
                }
            }
        }
    }

    /// The session's answers about zone lines and transfers, and the death
    /// that sends the player to their bind.
    pub(super) fn zoning_answer(
        &mut self,
        answer: &Admitted<ZoningAnswer>,
        news: &mut Changes,
        now: Instant,
    ) {
        let Admitted { session_id, event } = answer;
        match event {
            ZoningAnswer::DeathBind => {
                if self.session_id != Some(*session_id) {
                    news.ignored = true;
                    return;
                }
                if self.death.is_some() {
                    return;
                }
                self.death = Some(OwnDeath::BindTransfer { since: now });
                self.own_health(0);
                self.bled_out = None;
                self.zone.trade.exchange = None;
                // The reset's own changes are the whole of this update's.
                *news = self.reset(Reset::Died);
                news.notices.push(Notice::Slain {
                    victim: Party::Player,
                    killer: Party::Unseen,
                });
            }
            ZoningAnswer::TransferRejected { reason } => {
                self.transfer_refused(*session_id, *reason, news);
            }
            ZoningAnswer::LineRejected { reason } => {
                self.zone_line_refused(*session_id, reason, news);
            }
            ZoningAnswer::LocalPadRefused { revision, reason } => {
                if self
                    .pending_local_pad
                    .is_some_and(|pad| pad.session_id == *session_id && pad.revision == *revision)
                {
                    news.local_pad_refused = Some((*revision, reason.clone()));
                    // The host owns the single retry and reports only a final
                    // stop; an initial refusal can still finish successfully.
                } else {
                    news.ignored = true;
                }
            }
            ZoningAnswer::LineZones { zones } => {
                if self.session_id == Some(*session_id)
                    && (self.connected || self.zone.line_zones.staged)
                {
                    if self.zone.line_zones.destinations != *zones {
                        self.zone.line_zones.destinations.clone_from(zones);
                        self.zone.line_zones.revision =
                            self.zone.line_zones.revision.wrapping_add(1);
                    }
                } else {
                    news.ignored = true;
                }
            }
        }
    }
}
