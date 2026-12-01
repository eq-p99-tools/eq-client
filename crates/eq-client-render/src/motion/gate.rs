//! The input system's fifth phase: the gates a sample passes before the
//! frame builds one.

use super::enter::Entered;
use super::ready::Ready;
use super::{
    Duration, Held, InputReads, InputWrites, LiquidBasis, START_CYCLE_DURATION, melee, report_fall,
};

/// Runs the sample gates in the order the system always had them: a sample
/// still unanswered, the cycle's shortest span, and a landing's damage that
/// has to go first. None means the frame ends here, with
/// `Controls::sample.held` saying why. Otherwise returns the time since
/// the last accepted sample.
pub(super) fn gate(
    reads: &InputReads,
    writes: &mut InputWrites,
    entered: &Entered,
    settled: &Ready,
) -> Option<Duration> {
    let Entered {
        trace_melee,
        session_id,
        ..
    } = *entered;
    let Ready { now, .. } = *settled;
    let InputReads {
        online, options, ..
    } = reads;
    let InputWrites {
        outbox, controls, ..
    } = writes;
    if controls.sample.pending.is_some() {
        if trace_melee {
            melee::held("pending_sample");
        }
        if controls.liquid_basis(session_id, now) == LiquidBasis::Unconfirmed {
            controls.pause_prediction();
        }
        controls.sample.held = Some(Held::Waiting);
        return None;
    }
    let elapsed = now.duration_since(controls.sample.last_accepted);
    if elapsed < START_CYCLE_DURATION {
        if trace_melee {
            melee::held("sample_gate");
        }
        controls.sample.held = Some(Held::Gate);
        return None;
    }
    // A landing's damage goes before the next sample; a queue with no room
    // for it has none for the sample either.
    if let Some(cost) = controls.vertical.unreported.take() {
        controls.vertical.unreported =
            report_fall(outbox, online.world(), &options.options.qol, cost);
        if controls.vertical.unreported.is_some() {
            if trace_melee {
                melee::held("fall_report_pending");
            }
            controls.pause_prediction();
            controls.sample.held = Some(Held::Gate);
            return None;
        }
    }
    Some(elapsed)
}
