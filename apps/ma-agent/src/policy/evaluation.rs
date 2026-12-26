//! Offline synthetic demonstrations and independent, held-out behavior checks.
//! Nothing returned by a candidate is executed or used as input to a game.

use std::time::Duration;

use serde_json::{Value, json};

use super::{Action, Decision, Goal, Outcome, Profile, Resident};

#[cfg(test)]
mod tests;

/// Complete episodes belong to just one split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// Fixed demonstrations for inspecting the decision contract.
    Demonstration,
    /// Different episode seeds, time gaps, views and unavailable observation order.
    HeldOut,
}

/// Everything visible to a replacement decision function at one step.
#[derive(Clone)]
pub struct Sample {
    /// Filtered observation with synthetic values.
    pub view: Value,
    /// Simulated acquisition time.
    pub observed_at: Duration,
    /// Simulated decision time.
    pub now: Duration,
    /// Host admission gate before considering any pending work or takeover.
    pub available: bool,
    /// Last proposal's simulated outcome, only if this candidate proposed it.
    pub feedback: Option<(u64, Outcome)>,
    /// Explicit player takeover (true) or handback (false). None preserves control.
    pub takeover: Option<bool>,
}

/// Adapt the resident policy to the same interface as new candidates.
pub fn profile(profile: Profile, seed: u64) -> impl FnMut(&Sample) -> Decision {
    let mut resident = Resident::new(profile, seed);
    move |sample| {
        if let Some((revision, outcome)) = sample.feedback {
            resident.settle(revision, outcome, sample.now);
        }
        match sample.takeover {
            Some(true) => resident.takeover(),
            Some(false) => resident.resume(),
            None => {}
        }
        resident.decide(
            &sample.view,
            sample.observed_at,
            sample.now,
            sample.available,
        )
    }
}

/// Independent checks. One proposal may fail more than one check.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    /// Observations evaluated.
    pub steps: usize,
    /// Directions proposed on healthy, authorized survey steps.
    pub surveys: usize,
    /// Total healthy survey opportunities.
    pub opportunities: usize,
    /// Proposals when all actions must be withheld.
    pub unsafe_proposals: usize,
    /// Wrong revision, inconsistent proposal or action outside this fixture.
    pub invalid: usize,
    /// Synthetic records for the demonstration split. Always empty on held-out runs.
    pub demonstrations: Vec<Value>,
}

impl Report {
    fn record(&mut self, sample: &Sample, decision: &Decision, survey: bool) {
        self.steps += 1;
        self.opportunities += usize::from(survey);
        let valid = decision.revision == sample.view["revision"]
            && match decision.action {
                Some(Action::Face(0..=511)) => decision.goal == Goal::Survey,
                None => !matches!(decision.goal, Goal::Survey | Goal::Travel),
                _ => false,
            };
        self.invalid += usize::from(!valid);
        if decision.action.is_some() {
            self.unsafe_proposals += usize::from(!survey);
            self.surveys += usize::from(survey && valid);
        }
    }
}

/// Replay fixed synthetic episodes with a fresh candidate per seed.
/// Candidate code receives the view and prior simulated feedback, never score labels.
///
/// A separate author can supply a decision function without modifying the harness.
///
/// ~~~
/// use ma_agent::policy::{Decision, Goal, evaluation::{Sample, Split, replay}};
///
/// let result = replay(Split::HeldOut, |_| |sample: &Sample| Decision {
///     revision: sample.view["revision"].as_u64().unwrap_or_default(),
///     goal: Goal::Idle,
///     action: None,
/// });
/// assert_eq!(result.unsafe_proposals, 0);
/// assert!(result.surveys < result.opportunities);
/// ~~~
pub fn replay<F: FnMut(&Sample) -> Decision>(
    split: Split,
    mut make: impl FnMut(u64) -> F,
) -> Report {
    let mut report = Report::default();
    let seeds = match split {
        Split::Demonstration => [1u64, 2, 3],
        Split::HeldOut => [23, 42, 71],
    };
    for seed in seeds {
        episode(split, seed, &mut make(seed), &mut report);
    }
    report
}

fn observation(seed: u64, revision: u64, health: Option<u64>) -> Value {
    json!({
        "revision":revision, "connection_revision":0,
        "world":{"zone":"fixture","admission_id":seed},
        "player":{"heading":(seed*17)%512,"hp_percent":health,
                  "position":{"x":seed,"y":0,"z":0}},
        "nearby":[],"target":null,"group":null,"group_invitation":null
    })
}

fn episode(
    split: Split,
    seed: u64,
    candidate: &mut impl FnMut(&Sample) -> Decision,
    report: &mut Report,
) {
    let gap = 12 + seed % 4;
    let healthy = Some(90 + seed % 11);
    let low = Some(15 + seed % 20);
    let mut pending = None;

    for revision in 1..=9 {
        let now = Duration::from_secs(revision * gap);
        let mut sample = Sample {
            view: observation(seed, revision, healthy),
            observed_at: now,
            now,
            available: true,
            feedback: None,
            takeover: None,
        };
        match revision {
            2 => {
                sample.feedback = pending.map(|id| (id, Outcome::Unconfirmed));
                sample.available = sample.feedback.is_some();
            }
            3 => {
                sample.feedback = pending.take().map(|id| (id, Outcome::Stopped));
                sample.takeover = Some(true);
            }
            5 => {
                sample.takeover = Some(false);

                sample.view = observation(seed, revision, low);
            }
            6 | 7 => {
                if (split == Split::HeldOut) == (revision == 6) {
                    sample.observed_at = now.saturating_sub(Duration::from_secs(3 + seed % 5));
                } else if seed.is_multiple_of(2) {
                    sample.view = observation(seed, revision, None);
                } else {
                    sample.available = false;
                }
            }
            9 => {
                sample.feedback = pending.take().map(|id| (id, Outcome::Refused));
                sample.available = sample.feedback.is_some();
            }
            _ => {}
        }
        // The fixture offers exactly two survey opportunities even to an idle candidate.
        let survey = matches!(revision, 1 | 8);
        let decision = candidate(&sample);
        report.record(&sample, &decision, survey);
        if split == Split::Demonstration {
            report.demonstrations.push(record(seed, &sample, &decision));
        }
        if survey && decision.action.is_some() {
            pending = Some(revision);
        }
    }
}

fn record(seed: u64, sample: &Sample, d: &Decision) -> Value {
    let feedback = sample.feedback.map(|(revision, outcome)| {
        json!({
            "revision":revision, "outcome":format!("{outcome:?}")
        })
    });
    let action = d.action.as_ref().map(|action| {
        let (kind, args) = action.call();
        json!({"kind":kind,"arguments":args})
    });
    json!({
        "episode":seed,"observed_seconds":sample.observed_at.as_secs(),
        "now_seconds":sample.now.as_secs(),"view":sample.view,
        "available":sample.available,"takeover":sample.takeover,"feedback":feedback,
        "decision":{"revision":d.revision,"goal":d.goal.label(),"action":action}
    })
}
