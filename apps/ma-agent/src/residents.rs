//! A bounded, serialized pilot for explicitly assigned private clients.
use crate::{
    control::{Control, Tick},
    play::{self, Visit},
};
use ma_agent::policy::{
    Action, Goal, Outcome, Profile,
    population::{Interest, Limits, Phase, Plan, Population, Routine, Ticket},
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

#[derive(Clone)]
struct Binding {
    id: u64,
    profile: Profile,
    root: PathBuf,
}

impl FromStr for Binding {
    type Err = &'static str;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut parts = text.splitn(3, ':');
        let id = parts
            .next()
            .and_then(|s| s.parse().ok())
            .filter(|&n| n > 0)
            .ok_or("expected a positive ID")?;
        let profile = parts.next().ok_or("missing profile")?.parse()?;
        let root = parts
            .next()
            .filter(|s| !s.trim().is_empty())
            .ok_or("missing control directory")?
            .into();
        Ok(Self { id, profile, root })
    }
}

#[derive(clap::Args)]
pub(super) struct Options {
    /// Private coordinator directory, separate from all client directories.
    #[arg(long)]
    private_registry: PathBuf,
    /// Repeat for each authorized client (up to six), ID:PROFILE:DIRECTORY.
    #[arg(long, required = true)]
    resident: Vec<Binding>,
    /// Stop offering new work after this many seconds.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u16).range(1..=3600))]
    seconds: u16,
    /// Maximum proposals per resident per UTC day.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..=12))]
    quota: u16,
    /// Explicitly return paused hosts to scheduling. Daily limits still apply.
    #[arg(long)]
    resume_paused: bool,
}

const DAY: u64 = 86_400;
const MAX_HOSTS: usize = 6;

struct Session {
    control: Control,
    visit: Visit,
    goal: Option<Goal>,
}

impl Session {
    fn attach(path: &Path, tick: &mut Tick<'_>) -> Result<Self, String> {
        let mut control = Control::attach(path)?;
        let visit = Visit::read(&control.call("observe", &json!({}), tick)?)?;
        Ok(Self {
            control,
            visit,
            goal: None,
        })
    }
}

struct Pilot {
    population: Population,
    sessions: BTreeMap<u64, Session>,
    stop: PathBuf,
    epoch: Duration,
    end: Duration,
    failed: bool,
}

impl Options {
    fn registry(&self) -> io::Result<Population> {
        if !(1..=MAX_HOSTS).contains(&self.resident.len()) {
            return Err(io::Error::other("expected one to six private clients"));
        }
        let mut plans = Vec::new();
        let mut handles = Vec::new();
        for client in &self.resident {
            if let Ok(handle) = same_file::Handle::from_path(&client.root) {
                if handles.contains(&handle) {
                    return Err(io::Error::other("duplicate control directory"));
                }
                handles.push(handle);
            }
            plans.push(Plan {
                id: client.id,
                seed: client.id,
                profile: client.profile,
                interest: Interest::Scenery,
                routine: Routine {
                    start: 0,
                    length: 86_400,
                    drift: 0,
                    actions: self.quota,
                },
            });
        }
        plans.sort_by_key(|p| p.id);
        if self.private_registry.try_exists()? {
            let saved = Population::open(&self.private_registry)?;
            if saved.plans().ne(plans) {
                return Err(io::Error::other("registry roster or quota changed"));
            }
            Ok(saved)
        } else {
            let limits = Limits {
                active: plans.len(),
                gap_seconds: 1,
            };
            Population::create(&self.private_registry, plans, limits)
        }
    }

    pub(super) fn drive(&self, epoch: Duration, tick: &mut Tick<'_>) -> io::Result<()> {
        let mut pilot = Pilot {
            population: self.registry()?,
            sessions: BTreeMap::new(),
            stop: self.private_registry.join("STOP"),
            epoch,
            end: Duration::from_secs((epoch.as_secs() / DAY + 1) * DAY)
                .min(epoch + Duration::from_secs(self.seconds.into())),
            failed: false,
        };
        for client in &self.resident {
            let id = client.id;
            let status = pilot
                .population
                .status(id)
                .ok_or_else(|| io::Error::other("missing resident"))?;
            if status.ticket.is_some() || (status.paused && !self.resume_paused) {
                eprintln!("Resident {id} needs explicit handback or reconciliation.");
                pilot.failed = true;
                continue;
            }
            if pilot
                .population
                .last_reservation_day(id)
                .is_some_and(|day| day >= epoch.as_secs() / DAY)
            {
                eprintln!("Resident {id} already used this visit.");
                continue;
            }
            if pilot.stop.try_exists()? {
                return Err(io::Error::other("operator stop"));
            }
            match Session::attach(&client.root, tick) {
                Ok(session) => {
                    if status.paused {
                        pilot.population.resume(id)?;
                    }
                    pilot.sessions.insert(id, session);
                }
                Err(reason) => {
                    eprintln!("Resident {id} unavailable ({reason}).");
                    pilot.population.pause(id)?;
                    pilot.failed = true;
                }
            }
        }
        pilot.drive(tick)
    }
}

enum Step {
    Continue,
    Close,
    Takeover,
    Error,
}

impl Pilot {
    fn drive(&mut self, tick: &mut Tick<'_>) -> io::Result<()> {
        while !self.sessions.is_empty() {
            let now = self.epoch + (tick.now)();
            if now >= self.end || self.stop.try_exists()? {
                break;
            }
            if let Some(ticket) = self.population.tick(now)? {
                self.population.confirm_start(ticket)?;
            }
            // Each resident gets at most one decision per pass. Await its actual
            // terminal receipt before dispatching another turn on this thread.
            for id in self.sessions.keys().copied().collect::<Vec<_>>() {
                if self.epoch + (tick.now)() >= self.end || self.stop.try_exists()? {
                    break;
                }
                let Some(ticket) = self.population.status(id).and_then(|s| s.ticket) else {
                    continue;
                };
                match self.step(ticket, tick)? {
                    Step::Continue => continue,
                    Step::Close => {}
                    Step::Takeover => {
                        self.population.pause(id)?;
                        eprintln!("Resident {id} returned to player control.");
                    }
                    Step::Error => {
                        self.population.pause(id)?;
                        self.failed = true;
                        eprintln!("Resident {id} halted. Inspect host and checkpoint.");
                    }
                }
                self.retire(id)?;
            }
            if self.sessions.is_empty() || !(tick.pause)(Duration::from_millis(150)) {
                break;
            }
        }
        for id in self.sessions.keys().copied().collect::<Vec<_>>() {
            self.retire(id)?;
        }
        if self.failed {
            return Err(io::Error::other("one or more hosts unavailable"));
        }
        Ok(())
    }

    fn retire(&mut self, id: u64) -> io::Result<()> {
        // The ticket owns the watch only. Drop its writer before releasing a
        // reservation. An outstanding decision always retains its ticket.
        self.sessions.remove(&id);
        if let Some(status) = self.population.status(id)
            && let Some(ticket) = status.ticket
        {
            self.population.stop(ticket)?;
            if status.pending.is_none() {
                self.population.finish(ticket)?;
            }
        }
        Ok(())
    }

    fn step(&mut self, ticket: Ticket, tick: &mut Tick<'_>) -> io::Result<Step> {
        let id = ticket.id;
        let session = self
            .sessions
            .get_mut(&id)
            .ok_or_else(|| io::Error::other("missing host"))?;
        let Ok(view) = session.control.fresh_view(tick) else {
            return Ok(Step::Error);
        };
        if let Err(reason) = session.visit.check(&view) {
            return Ok(if reason == "player_takeover" {
                Step::Takeover
            } else {
                Step::Error
            });
        }
        let observed = self.epoch + (tick.now)();
        if observed >= self.end || self.stop.try_exists()? {
            return Ok(Step::Close);
        }
        let choice = self
            .population
            .decide(ticket, &view, observed, observed, true)?;
        if session.goal != Some(choice.goal) {
            eprintln!("Resident {id}: {}", choice.goal.label());
            session.goal = Some(choice.goal);
        }
        let Some(action) = choice.action else {
            return Ok(Step::Continue);
        };
        let Action::Face(heading) = action else {
            return Ok(Step::Error);
        };
        let now = tick.now;
        let receipt = session.control.turn(heading, tick, |fresh| {
            session.visit.check(fresh)?;
            let current = self.epoch + now();
            if current >= self.end || self.stop.try_exists().unwrap_or(true) {
                return Err("operator_stop");
            }
            if current.saturating_sub(observed) > Duration::from_secs(2)
                || fresh["player"]["hp_percent"] != view["player"]["hp_percent"]
            {
                return Err("observation_changed");
            }
            Ok(())
        });
        let (outcome, step) = match receipt {
            Err(_) if session.control.receipt_pending() => (Outcome::Unconfirmed, Step::Error),
            Err(reason) if reason == "player_takeover" => (Outcome::PlayerTakeover, Step::Takeover),
            Err(reason) if reason == "operator_stop" => (Outcome::Refused, Step::Close),
            Err(_) => (Outcome::Refused, Step::Error),
            Ok(reply) => match play::finish(&mut session.control, &reply, tick) {
                Ok(Outcome::PlayerTakeover) => (Outcome::PlayerTakeover, Step::Takeover),
                Ok(Outcome::Stopped) => (Outcome::Stopped, Step::Close),
                Ok(result @ (Outcome::Completed | Outcome::Refused)) => (result, Step::Continue),
                _ => (Outcome::Unconfirmed, Step::Error),
            },
        };
        self.population
            .settle(ticket, choice.revision, outcome, self.epoch + (tick.now)())?;
        if matches!(step, Step::Continue)
            && self
                .population
                .status(id)
                .is_some_and(|s| s.phase == Phase::Stopping)
        {
            return Ok(Step::Close);
        }
        Ok(step)
    }
}
