//! Stateful decisions for a single private test resident. No transport or game input.

use std::str::FromStr;
use std::time::Duration;

use serde_json::{Value, json};

pub mod evaluation;
pub mod population;
mod view;
use view::Guide;

#[cfg(test)]
mod tests;

/// Choose a resident's priorities. All profiles use the same safety checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Frequently scan the surroundings.
    Scout,
    /// Stay with an existing party.
    Companion,
    /// Rest sooner and occasionally look around.
    Homebody,
}

impl FromStr for Profile {
    type Err = &'static str;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "scout" => Ok(Self::Scout),
            "companion" => Ok(Self::Companion),
            "homebody" => Ok(Self::Homebody),
            _ => Err("expected scout, companion or homebody"),
        }
    }
}

/// Explain each decision to the observer, including waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    /// A human has control.
    Paused,
    /// An operation has no definitive result yet.
    Pending,
    /// The runner or current observation cannot authorize an action.
    Unavailable,
    /// Waiting for the next scheduled decision.
    Waiting,
    /// Conserve health.
    Rest,
    /// Remain near the party.
    Social,
    /// Take a break.
    Idle,
    /// Survey without stepping.
    Survey,
    /// Take a short step towards a preselected guide.
    Travel,
}

impl Goal {
    /// Public, bounded description with no observed names.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Paused => "Player has control",
            Self::Pending => "Waiting for the previous action's result",
            Self::Unavailable => "Waiting for a fresh, ready view",
            Self::Waiting => "Waiting for the next decision",
            Self::Rest => "Resting until health recovers",
            Self::Social => "Taking a break with the group",
            Self::Idle => "Taking a quiet break",
            Self::Survey => "Looking around from here",
            Self::Travel => "Moving briefly towards the approved guide",
        }
    }
}

/// A single proposed action. The host still checks ownership and safety at dispatch.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Look in an absolute EQ direction.
    Face(u16),
    /// One bounded approach of the current approved NPC.
    Approach,
}

impl Action {
    /// Existing typed bridge call arguments. Use only against the deciding observation.
    pub fn call(&self) -> (&'static str, Value) {
        match self {
            Self::Face(heading) => ("face", json!({"heading":heading})),
            Self::Approach => ("approach", json!({"distance":10,"duration_ms":300})),
        }
    }
}

/// Each action must be settled using its exact decision revision.
#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    /// Filtered status revision, or zero for missing input.
    pub revision: u64,
    /// Watcher explanation.
    pub goal: Goal,
    /// None requires no input.
    pub action: Option<Action>,
}

/// Observed outcome of an action. Submission alone is never completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The operation ended normally. Observe again to learn its effect.
    Completed,
    /// Definite refusal, including a locally rejected proposal.
    Refused,
    /// Confirmed stop.
    Stopped,
    /// No definitive result. Keep waiting.
    Unconfirmed,
    /// The player interrupted and ended this operation.
    PlayerTakeover,
}

/// One resident per client lifetime. Times must use one monotonic origin.
pub struct Resident {
    profile: Profile,
    seed: u64,
    next: Duration,
    revision: u64,
    pending: Option<u64>,
    paused: bool,
    resting: bool,
    guide: Option<Guide>,
}

impl Resident {
    /// A stable seed reproduces decisions given the same observations and timing.
    pub const fn new(profile: Profile, seed: u64) -> Self {
        Self {
            profile,
            seed,
            next: Duration::ZERO,
            revision: 0,
            pending: None,
            paused: false,
            resting: false,
            guide: None,
        }
    }

    /// Latch player control immediately. The host must also stop any active input.
    pub fn takeover(&mut self) {
        self.paused = true;
        self.guide = None;
    }

    /// Only on explicit player handback. Outstanding actions still need settlement.
    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// Authorize a single short approach after independently checking the route.
    /// The very next decision consumes permission even if no action is proposed.
    pub fn allow_approach(&mut self, view: &Value) -> bool {
        self.guide = if self.paused || self.pending.is_some() {
            None
        } else {
            Guide::read(view)
        };
        self.guide.is_some()
    }

    /// Resolve only the proposal associated with this observation.
    pub fn settle(&mut self, revision: u64, outcome: Outcome, now: Duration) -> bool {
        if self.pending != Some(revision) {
            return false;
        }
        match outcome {
            Outcome::Unconfirmed => return true,
            Outcome::PlayerTakeover => self.takeover(),
            Outcome::Refused | Outcome::Stopped => {
                self.next = self.next.max(now.saturating_add(Duration::from_secs(15)));
            }
            Outcome::Completed => {}
        }
        self.pending = None;
        true
    }

    /// Supply the filtered observe result, its acquisition time and the current time.
    /// Available means authorized, safe and idle, including no unrelated pending work.
    pub fn decide(
        &mut self,
        view: &Value,
        observed_at: Duration,
        now: Duration,
        available: bool,
    ) -> Decision {
        self.consider(view, observed_at, now, available, None)
    }
    fn consider(
        &mut self,
        view: &Value,
        observed_at: Duration,
        now: Duration,
        available: bool,
        preference: Option<Goal>,
    ) -> Decision {
        let revision = view["revision"].as_u64().unwrap_or_default();
        let fresh = revision > self.revision
            && now
                .checked_sub(observed_at)
                .is_some_and(|age| age <= Duration::from_secs(2));
        self.revision = self.revision.max(revision);
        let guide = self.guide.take();
        let wait = |goal| Decision {
            revision,
            goal,
            action: None,
        };
        if self.paused {
            return wait(Goal::Paused);
        }
        if self.pending.is_some() {
            return wait(Goal::Pending);
        }
        let Some((hp, facing)) = view::player_state(view).filter(|_| fresh && available) else {
            return wait(Goal::Unavailable);
        };

        if guide.is_some() && guide != Guide::read(view) {
            return wait(Goal::Unavailable);
        }
        let (low, interval, idle) = match self.profile {
            Profile::Scout => (40, 3, 10),
            Profile::Companion => (55, 5, 35),
            Profile::Homebody => (70, 9, 70),
        };
        self.resting = hp < low || (self.resting && hp < low + 15);
        if self.resting {
            return wait(Goal::Rest);
        }
        if now < self.next {
            return wait(Goal::Waiting);
        }
        // One reproducible draw per decision slot, independent of polling rate.
        self.seed = self
            .seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let draw = self.seed >> 32;
        self.next = now.saturating_add(Duration::from_millis(interval * 1000 + draw % 3000));
        if self.profile == Profile::Companion && view::in_party(view) {
            return wait(Goal::Social);
        }
        if let Some(goal) = preference {
            return wait(goal);
        }
        let (goal, action) = if guide.is_some() {
            (Goal::Travel, Action::Approach)
        } else if draw / 3000 % 100 < idle {
            return wait(Goal::Idle);
        } else {
            let heading = match draw / 300_000 % 4 {
                0 => 0,
                1 => 128,
                2 => 256,
                _ => 384,
            };
            let change = (f64::from(heading) - facing).rem_euclid(512.0);
            let heading = if (32.0..=480.0).contains(&change) {
                heading
            } else {
                (heading + 128) % 512
            };
            (Goal::Survey, Action::Face(heading))
        };
        self.pending = Some(revision);
        Decision {
            revision,
            goal,
            action: Some(action),
        }
    }
}
