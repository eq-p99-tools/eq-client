//! Recalculate authoritative movement prerequisites; absence is never a zero load.
use crate::{
    online::OnlineState,
    outbox::Outbox,
    resources::attributes::{self, Attribute},
};
use bevy::prelude::*;
use eq_client_assets::spells::Effect;
use eq_client_core::{
    ClientCommand, SpeedInputState, SpeedInputUnavailable as Missing, SpeedInputs,
    world::ClientWorld,
};
#[cfg(test)]
use eq_client_core::{EqMacFatigueInputs, GameDialect, buffs::Carried};
use eq_client_core::{movement::MotionCommand, qol::Fix, stamp::Stamp};
#[cfg(test)]
use eq_client_movement::speed::project;
use eq_client_movement::speed::{
    Projected, ROOT, Remembered, Reported, calculate, calculate_with_weight, known_slowing,
    reported,
};
pub(super) use eq_client_movement::speed::{known_food, meal_stat, meals};

/// Whether the movement inputs leave a root out: the player's Ignore Roots
/// setting ([`Fix::IgnoreRoots`]), where the session offers gameplay
/// departures. A snare and every other term stay as they are.
pub(crate) fn ignores_roots(qol: &eq_client_core::qol::Settings, world: &ClientWorld) -> bool {
    qol.on(Fix::IgnoreRoots) && world.can(eq_client_core::Capability::GameplayDepartures)
}

/// The effects the movement inputs read for a spell: all of them, or all
/// but a root's where the player ignores roots ([`ignores_roots`]).
fn mechanics(
    spells: &crate::spellbook::SpellNames,
    ignore_roots: bool,
) -> impl Fn(u32) -> Option<Vec<Effect>> + Copy + '_ {
    move |id| {
        spells.mechanics(id).map(|mechanics| {
            mechanics
                .effects
                .iter()
                .filter(|effect| !(ignore_roots && effect.id == ROOT))
                .copied()
                .collect()
        })
    }
}

/// The same typed readiness result for movement reporting and script diagnostics.
pub(crate) fn inputs(
    world: &ClientWorld,
    spells: &crate::spellbook::SpellNames,
    ignore_roots: bool,
) -> SpeedInputState {
    match calculate(world, mechanics(spells, ignore_roots)) {
        Ok(Projected {
            inputs,
            exact: true,
            ..
        }) => SpeedInputState::Ready(inputs),
        Ok(_) => SpeedInputState::Unavailable(Missing::Effects),
        Err(reason) => SpeedInputState::Unavailable(reason),
    }
}

/// Whether the player is rooted, as far as the client can prove: the exact
/// inputs say so, or a root among the effects it can evaluate. Never while
/// the player ignores roots ([`ignores_roots`]).
pub(crate) fn rooted(
    world: &ClientWorld,
    spells: &crate::spellbook::SpellNames,
    ignore_roots: bool,
) -> bool {
    match inputs(world, spells, ignore_roots) {
        SpeedInputState::Ready(inputs) => inputs.rate <= -1000,
        _ => {
            known_slowing(world, mechanics(spells, ignore_roots)).is_some_and(|rate| rate <= -1000)
        }
    }
}

/// Explain the actual calculation failure without changing its prerequisites.
/// A complete snapshot can still lack affecting item/spell details, which a
/// later server report does not necessarily repair. Cursor receipt matters;
/// knowledge of the bank balance does not.
fn readiness_reason(world: &ClientWorld, reason: Missing) -> &'static str {
    match reason {
        Missing::Attributes => "Movement paused: waiting for character information.",
        Missing::Inventory if world.worker_inventory().ground_drop_projected() => {
            "Movement paused: the submitted drop needs current inventory weight."
        }
        Missing::Inventory
            if !world.worker_inventory().received() || world.worker_inventory().stale() =>
        {
            "Movement paused: waiting for inventory information."
        }
        Missing::Inventory => "Movement paused: item details are unavailable.",
        Missing::Coins if world.coins().is_none() => {
            "Movement paused: waiting for carried coin information."
        }
        Missing::Coins => "Movement paused: waiting for cursor coin information.",
        // An affecting equipment history with no live prediction left to
        // confirm ends only with a full inventory snapshot or a settlement.
        Missing::Prediction
            if world.worker_inventory().equipment_history_uncertain()
                && !world.worker_inventory().predicted() =>
        {
            "Movement paused: equipment changes need a full inventory refresh."
        }
        Missing::Prediction if !world.worker_inventory().predicted() => {
            "Movement paused: weight changes need a full inventory refresh."
        }
        Missing::Prediction => "Movement paused: waiting for item changes to be confirmed.",
        Missing::Effects if world.buffs().slots().is_none() => {
            "Movement paused: waiting for buff information."
        }
        Missing::Effects => "Movement paused: spell or item effect details are unavailable.",
    }
}

/// Display provenance travels with the value; it is never a speed report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DisplayLoad {
    pub weight: u16,
    pub capacity: Option<u32>,
    pub forecasted: bool,
}

/// Numeric script compatibility. The report also exposes forecast provenance.
pub(crate) fn load(
    world: &ClientWorld,
    spells: &crate::spellbook::SpellNames,
) -> Option<(u16, Option<u32>)> {
    display_load(world, spells).map(|load| (load.weight, load.capacity))
}

/// Inventory and script presentation only. A pending carried-move endpoint is
/// provisional. Movement still requires `movement_weight`.
pub(crate) fn display_load(
    world: &ClientWorld,
    spells: &crate::spellbook::SpellNames,
) -> Option<DisplayLoad> {
    let weight = attributes::weight(world, spells)?;
    let capacity = if crate::generations::dialect(world.generation()).attribute_text_read {
        // Titanium's limit is the strength in force, whatever movement can
        // prove: its own limit leaves some strength out and is never higher.
        world.player().and_then(|player| {
            player.base_attributes?;
            let (strength, _) = attributes::value(world, spells, player, Attribute::Strength);
            u32::try_from(strength).ok()
        })
    } else {
        let projected = calculate_with_weight(world, mechanics(spells, false), weight.tenths);
        let value = projected.ok().filter(|value| value.exact)?;
        Some(effective_capacity(world, value.inputs))
    };
    Some(DisplayLoad {
        weight: weight.whole,
        capacity,
        forecasted: weight.forecasted,
    })
}

/// Whether the session grants the player positive movement now, kept or
/// exact.
fn moving_granted(world: &ClientWorld) -> bool {
    world.motion().is_some_and(|motion| {
        motion
            .units_per_second
            .is_some_and(|speed| speed.is_finite() && speed > 0.0)
    })
}

/// Display current capacity through the network-owned fatigue formula without
/// changing the posted report or manufacturing a new acceptance receipt.
fn effective_capacity(world: &ClientWorld, inputs: SpeedInputs) -> u32 {
    if world.generation().uses_fatigue_for_carry_capacity() {
        inputs.eqmac_capacity(world.nourishment().and_then(|n| n.fatigue))
    } else {
        inputs.capacity
    }
}

/// Automatic report identity and queue retry state for the current admission.
#[derive(Default)]
pub(crate) struct Reports {
    next_id: u64,
    current: Option<Report>,
    /// The inputs last reported in this admission, exact or bounded: what the
    /// session keeps in force while new ones are unproven.
    proven: Option<(u64, Remembered)>,
}

/// One logical report, retained across queue retries. Its id also distinguishes
/// recovery to identical values from an earlier report still in flight.
struct Report {
    session_id: u64,
    revision: u64,
    id: u64,
    state: SpeedInputState,
    posted: bool,
}

impl Reports {
    fn prepare(&mut self, session_id: u64, revision: u64, state: SpeedInputState) -> &mut Report {
        if self.current.as_ref().is_none_or(|report| {
            (report.session_id, report.revision, report.state) != (session_id, revision, state)
        }) {
            self.next_id = self.next_id.wrapping_add(1);
            self.current = Some(Report {
                session_id,
                revision,
                id: self.next_id,
                state,
                posted: false,
            });
        }
        self.current.as_mut().expect("current report was prepared")
    }
}

impl Report {
    /// Whether the session has accepted this exact posted report, granted or
    /// not; the receipt's identity test is the one [`Self::granted`] applies.
    fn accepted(&self, world: &ClientWorld) -> bool {
        let (true, SpeedInputState::Ready(inputs), Some(accepted)) =
            (self.posted, self.state, world.accepted_speed_inputs())
        else {
            return false;
        };
        (
            accepted.session_id,
            accepted.revision,
            accepted.report_id,
            accepted.inputs,
        ) == (self.session_id, self.revision, self.id, inputs)
    }

    /// A receipt can clear only its exact posted ready report. An old cached or
    /// in-flight receipt cannot clear a replacement wait. Withdrawal invalidates
    /// the receipt even if its inputs are unchanged.
    fn granted(&self, world: &ClientWorld) -> bool {
        let (true, SpeedInputState::Ready(inputs), Some(accepted), Some(motion)) = (
            self.posted,
            self.state,
            world.accepted_speed_inputs(),
            world.motion(),
        ) else {
            return false;
        };
        accepted.granted
            && (
                accepted.session_id,
                accepted.revision,
                accepted.report_id,
                accepted.inputs,
            ) == (self.session_id, self.revision, self.id, inputs)
            && motion
                .units_per_second
                .is_some_and(|speed| speed.is_finite() && speed > 0.0)
    }
}

/// Recalculate, show the current prerequisite, and report through the normal
/// outbox. Only the session's exact accepted positive grant clears the wait.
pub(crate) fn report(
    online: Res<OnlineState>,
    outbox: ResMut<Outbox>,
    spells: Res<crate::spellbook::SpellNames>,
    options: Res<crate::options::OptionsState>,
    mut notices: ResMut<crate::notices::Lines>,
    mut reports: Local<Reports>,
) {
    let world = online.world();
    let (Some(session_id), Some(revision)) = (world.session_id(), world.speed_input_revision())
    else {
        reports.current = None;
        notices.movement.set("");
        return;
    };
    if !online.enabled || !online.in_world() {
        reports.current = None;
        notices.movement.set("");
        return;
    }
    let last = reports
        .proven
        .filter(|(admission, _)| *admission == session_id)
        .map(|(_, inputs)| inputs);
    let Reported { state, remember } = reported(
        world,
        mechanics(&spells, ignores_roots(&options.options.qol, world)),
        last,
    );
    if let Some(inputs) = remember {
        reports.proven = Some((session_id, inputs));
    }
    let report = reports.prepare(session_id, revision, state);
    // The reason can change within one unavailable category (for example,
    // purse receipt leaves only cursor coins missing), even with no new report.
    // With a grant in force the session keeps it while it takes a new
    // report, or while the inputs are unproven, so there is nothing to say.
    let granted = moving_granted(world);
    notices.movement.set(match state {
        _ if granted => "",
        SpeedInputState::Unavailable(missing) | SpeedInputState::Bounded { missing, .. } => {
            readiness_reason(world, missing)
        }
        SpeedInputState::Ready(_) if report.granted(world) => "",
        // Say which step is outstanding: the session's acceptance of this
        // exact report, or a positive movement grant after it.
        SpeedInputState::Ready(_) if report.accepted(world) => {
            "Movement paused: the movement inputs were accepted; waiting for a movement grant."
        }
        SpeedInputState::Ready(_) => {
            "Movement paused: waiting for the session to accept the movement inputs."
        }
    });
    if !report.posted {
        report.posted = outbox.tell(
            world,
            ClientCommand::Motion(Stamp::now(session_id).on(MotionCommand::SpeedInputs {
                revision,
                report_id: report.id,
                state,
            })),
        );
    }
}

/// Registers the speed inputs' report, after the No Drop command and the
/// disciplines and before the confirmation's buttons in the frame's input.
pub(crate) struct SpeedPlugin;

impl Plugin for SpeedPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            report
                .after(crate::trade::no_drop::command)
                .after(crate::disciplines::run)
                .before(crate::confirm::buttons)
                .in_set(crate::Stage::Input),
        );
    }
}

#[cfg(test)]
mod tests;
