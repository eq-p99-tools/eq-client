//! Per-admission evidence for requests already delivered to the session.
//! A control change invalidates future decisions but cannot unsend a request.

use crate::{
    Ability, ActionHead, ActionOutcome, ActionOutcomeStage as Stage, CombatRequest,
    ConfirmationKind as Kind, FeedbackKind, PostureChoice, TargetAction,
};
use std::time::{Duration, Instant};

/// A typed result correlated by the host with one specific outbox sequence.
/// Unattributed combat messages belong in the event stream only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandEvidence {
    /// The observed state of auto-attack.
    Attack(bool),
    /// A skill started, with its target binding if applicable.
    Ability(Ability, Option<(u16, u64)>),
    /// Posture the client observed.
    Posture(PostureChoice),
    /// Consider response, pinned to the incarnation originally queried.
    Consider(u16, u64),
    /// The session submitted a social request. The recipient may still refuse.
    SocialSubmitted,
    /// Negative feedback for the correlated command.
    Failed(FeedbackKind),
}

impl CommandEvidence {
    pub(crate) fn expected(command: &CombatRequest) -> Option<Self> {
        Some(match *command {
            CombatRequest::AttackOff => Self::Attack(false),
            CombatRequest::AttackOn(_) => Self::Attack(true),
            CombatRequest::Ability(ability, key) => Self::Ability(ability, key),
            CombatRequest::Posture(choice) => Self::Posture(choice),
            CombatRequest::Target(TargetAction::Consider { spawn_id, revision }) => {
                Self::Consider(spawn_id, revision)
            }
            // Selection has a stronger correlation rule in ActionArbiter.
            CombatRequest::Target(_) => return None,
            CombatRequest::Social(_) => Self::SocialSubmitted,
        })
    }

    pub(crate) fn stage(self) -> Stage {
        Stage::Confirmed(match self {
            Self::Attack(_) => Kind::AttackChanged,
            Self::Ability(..) => Kind::AbilityStarted,
            Self::Posture(_) => Kind::PostureChanged,
            Self::Consider(..) => Kind::Considered,
            Self::SocialSubmitted => Kind::SocialSubmitted,
            Self::Failed(reason) => return Stage::Failed(reason),
        })
    }
}

#[derive(Debug)]
struct Submission {
    tick: u64,
    seq: u64,
    head: ActionHead,
    expected: CommandEvidence,
    sent: Instant,
}

impl Submission {
    fn outcome(&self, stage: Stage) -> ActionOutcome {
        ActionOutcome {
            origin_tick_id: self.tick,
            head: self.head,
            stage,
        }
    }
}

#[derive(Default, Debug)]
pub(crate) struct OutcomeTracker(Vec<Submission>);

impl OutcomeTracker {
    pub(crate) fn sent(
        &mut self,
        tick: u64,
        seq: u64,
        head: ActionHead,
        expected: CommandEvidence,
    ) {
        self.0.push(Submission {
            tick,
            seq,
            head,
            expected,
            sent: Instant::now(),
        });
    }

    pub(crate) fn settle(&mut self, seq: u64, evidence: CommandEvidence) -> Option<ActionOutcome> {
        let i = self.0.iter().position(|p| p.seq == seq)?;
        if !matches!(evidence, CommandEvidence::Failed(_)) && self.0[i].expected != evidence {
            return None;
        }
        Some(self.0.remove(i).outcome(evidence.stage()))
    }

    pub(crate) fn expire(&mut self, now: Instant, timeout: Duration) -> Vec<ActionOutcome> {
        let count = self
            .0
            .partition_point(|p| now.saturating_duration_since(p.sent) >= timeout);
        self.0
            .drain(..count)
            .map(|p| p.outcome(Stage::TimedOut))
            .collect()
    }
}
