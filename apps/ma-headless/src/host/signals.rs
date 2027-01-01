//! Only displayed group speech from current members reaches the rules.
//! Crossing reports and explicit pull holds or releases can cross zones.
use super::{ClientWorld, Host, Instant, Sender, Wait, WorldUpdate};
use crate::run::camp::Plan;
use eq_client_agent::SignalOrigin as Origin;
use eq_client_agent::{AgentEvent, ChatChannel, CombatRequest, SocialAction, observed_roster};
use eq_client_core::group::GroupUpdate;
use std::{collections::VecDeque, time::Duration};

/// Urgent lines bypass ordinary spacing, but never their own repeat limit.
const SPACING: Duration = Duration::from_secs(10);
/// A person who is low says so by then. An agent may have to wait for its
/// own spacing first.
const PERSON_ANSWERS: Duration = Duration::from_secs(5);
const AGENT_ANSWERS: Duration = Duration::from_secs(12);
/// Before a low line is repeated, or a check that nobody answered.
const REPEAT: Duration = Duration::from_secs(30);
/// A person may still be crossing the zone line after camp quiets down.
const PERSON_CROSSING: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Low,
    Ready,
    Check,
    ReadyCheck,
    NotReady,
    Incoming,
    CancelPull,
    Help,
    Run,
    Zoned,
    Tanking,
    Pulling,
    AtWatch,
}

struct Phrase {
    words: &'static str,
    kind: Kind,
    channel: ChatChannel,
    argument: bool,
    lifetime: Duration,
    closes: Option<Kind>,
}

const fn group(words: &'static str, kind: Kind, seconds: u64) -> Phrase {
    Phrase {
        words,
        kind,
        channel: ChatChannel::Group,
        argument: false,
        lifetime: Duration::from_secs(seconds),
        closes: match kind {
            Kind::Low => Some(Kind::Ready),
            Kind::Ready => Some(Kind::Low),
            Kind::CancelPull => Some(Kind::Incoming),
            Kind::AtWatch
            | Kind::Check
            | Kind::NotReady
            | Kind::ReadyCheck
            | Kind::Incoming
            | Kind::Help
            | Kind::Run
            | Kind::Zoned
            | Kind::Tanking
            | Kind::Pulling => None,
        },
    }
}

// Allow a 60-second return plus up to 33 seconds for Feign Death and standing up.
const INCOMING: Phrase = group("inc", Kind::Incoming, 95);

// The first spelling of each signal is also its outgoing form.
const PHRASES: &[Phrase] = &[
    group("ready to return", Kind::AtWatch, 2 * REPEAT.as_secs()),
    group("low mana, hold pulls", Kind::Low, 90),
    group("low mana", Kind::Low, 90),
    group("ready?", Kind::ReadyCheck, AGENT_ANSWERS.as_secs()),
    group("not ready", Kind::NotReady, 0),
    group("ready", Kind::Ready, 90),
    group("mana check", Kind::Check, SPACING.as_secs()),
    group("oom?", Kind::Check, SPACING.as_secs()),
    group("lom?", Kind::Check, SPACING.as_secs()),
    group("mana?", Kind::Check, SPACING.as_secs()),
    group("are you oom", Kind::Check, SPACING.as_secs()),
    group("are you oom?", Kind::Check, SPACING.as_secs()),
    group("you oom", Kind::Check, SPACING.as_secs()),
    group("you oom?", Kind::Check, SPACING.as_secs()),
    Phrase {
        argument: true,
        ..INCOMING
    },
    INCOMING,
    group("pull cancelled", Kind::CancelPull, 0),
    group("pulling", Kind::Pulling, 90),
    group("tanking", Kind::Tanking, 90),
    group("help", Kind::Help, 60),
    group("run", Kind::Run, SPACING.as_secs()),
    group("zoned", Kind::Zoned, SPACING.as_secs()),
    group("across", Kind::Zoned, SPACING.as_secs()),
    group("im in", Kind::Zoned, SPACING.as_secs()),
    group("lom", Kind::Low, 90),
    group("oom", Kind::Low, 90),
];

#[derive(Clone, PartialEq, Eq)]
struct Member {
    place: u8,
    name: String,
    binding: (u16, u64),
    caster: bool,
}

pub(crate) fn has_mana(class: Option<u8>) -> bool {
    use eq_client_core::resources::ManaAttribute;
    matches!(
        class.and_then(|id| ManaAttribute::for_class(u32::from(id))),
        Some(ManaAttribute::Wisdom | ManaAttribute::Intelligence)
    )
}

fn roster(world: &ClientWorld) -> Vec<Member> {
    observed_roster(world)
        .into_iter()
        .filter_map(|row| {
            let id = row.spawn_id?;
            if row.hp_pct == Some(0) || world.spawn(id)?.is_corpse() || world.is_player(id) {
                return None;
            }
            Some(Member {
                place: row.roster_index,
                name: row.name,
                binding: (id, row.revision?),
                caster: has_mana(row.class_id),
            })
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct PullCalls {
    pub incoming: bool,
    pub help: bool,
    pub resumed: Option<Instant>,
}

pub(crate) struct Reply {
    pub caster: bool,
    pub away: Option<bool>,
    pub mana: Option<(bool, Instant)>,
}

struct Speech {
    member: Member,
    away: Option<bool>,
    mana: Option<(bool, Instant)>,
}

struct Signal {
    member: Member,
    kind: Kind,
    heard: Instant,
    expires: Instant,
    closes: Option<Kind>,
    origin: Origin,
    argument: Option<String>,
}

fn parse(member: &Member, channel: ChatChannel, text: &str, now: Instant) -> Option<Signal> {
    // Only questions can match a question. Never turn "run?" into an order.
    let text = text.trim();
    let bare = text.trim_end_matches(['!', '.', '?', ',']);
    let question = text.contains('?');
    for row in PHRASES.iter().filter(|row| row.channel == channel) {
        let argument = if question {
            if !matches!(row.kind, Kind::Check | Kind::ReadyCheck)
                || !bare.eq_ignore_ascii_case(row.words.trim_end_matches('?'))
            {
                continue;
            }
            None
        } else if row.argument {
            let Some((words, argument)) = bare.split_once(' ') else {
                continue;
            };
            if argument.is_empty() || !words.eq_ignore_ascii_case(row.words) {
                continue;
            }
            Some(argument.trim().chars().take(80).collect())
        } else if bare.eq_ignore_ascii_case(row.words) {
            None
        } else {
            continue;
        };
        return Some(Signal {
            member: member.clone(),
            kind: row.kind,
            heard: now,
            expires: now + row.lifetime,
            closes: row.closes,
            origin: Origin::Phrase,
            argument,
        });
    }
    None
}

#[derive(Default, PartialEq)]
enum RetreatCall {
    #[default]
    Quiet,
    Pending,
    Heard,
    Sent,
}

#[derive(Default, PartialEq)]
enum CrossingCall {
    #[default]
    Quiet,
    Heard,
    Sent,
}

#[derive(Default)]
enum AdmissionRoster {
    #[default]
    Awaiting,
    Seen,
}

#[derive(Default)]
pub(super) struct Signals {
    pub(super) rest_log: super::WaitLog,
    at_watch: Option<Instant>,
    heard: Vec<Signal>,
    awaiting: Vec<String>,
    checked_cleric: Option<(u16, u64)>,
    // An explicit request belongs to the person, even out of sight.
    holds: Vec<(String, Instant)>,
    roster: AdmissionRoster,
    ask_hold: Option<Instant>,
    asked_hold: Option<Instant>,
    restored: bool,
    speech: Vec<Speech>,
    ask_healer: Option<Instant>,
    low_question: Option<Instant>,
    asked_low: Option<Instant>,
    asked_healer: Option<Instant>,
    // Whose mana the next and the last "ready?" is about.
    ask_mana: Vec<(u16, u64)>,
    asked_mana: Vec<(u16, u64)>,
    ask_tank: Option<(u16, u64)>,
    asked_tank: Option<((u16, u64), Instant)>,
    // Private, bounded and never serialized. No free-text rules.
    unmatched: VecDeque<(Member, Instant, String)>,
    check: Option<Instant>,
    // The last check, until it is answered.
    unanswered: Option<Instant>,
    asking: bool,
    retreat_call: RetreatCall,
    person_crossing_until: Option<Instant>,
    crossing: CrossingCall,
    seen: Vec<String>,
    zone: String,
    incoming: Option<PullLine>,
    last_line: Option<Instant>,
    recent_urgent: Vec<(Instant, String)>,
    announced: Option<Kind>,
    low: bool,
    roles: Announcements,
}

enum PullLine {
    Pending(String, Instant),
    Sent,
    Cancel(Instant),
}

#[derive(Default)]
struct Announcements {
    said_tank: bool,
    said_pull: bool,
    pending: Option<Kind>,
}

impl Signals {
    #[cfg(test)]
    pub(super) fn has_incoming(&self) -> bool {
        matches!(self.incoming, Some(PullLine::Pending(..)))
    }

    pub(super) fn await_ready(&mut self, name: String) {
        if !self.awaiting.contains(&name) {
            self.awaiting.push(name);
        }
    }

    pub(super) fn restored(&mut self) {
        self.restored = true;
    }

    fn refresh(&mut self, members: &[Member], now: Instant) {
        self.speech.retain(|s| members.contains(&s.member));
        self.heard
            .retain(|s| now < s.expires && members.contains(&s.member));
        self.unmatched.retain(|(m, at, _)| {
            members.contains(m) && now.saturating_duration_since(*at) < Duration::from_secs(90)
        });
    }

    // Keep sightings across a bind in the same zone, and a known crossing:
    // a member who dies after it still has nobody to wait for at camp.
    // A person's hold also survives the puller's own death or zone change.
    pub(super) fn reset_admission(&mut self) {
        *self = Self {
            holds: std::mem::take(&mut self.holds),
            asked_hold: self.asked_hold,
            awaiting: std::mem::take(&mut self.awaiting),
            seen: std::mem::take(&mut self.seen),
            zone: std::mem::take(&mut self.zone),
            crossing: std::mem::take(&mut self.crossing),
            ..Self::default()
        };
    }

    pub(super) fn observe(&mut self, world: &ClientWorld) {
        if !world.in_world() {
            return;
        }
        if self.zone != world.zone() {
            self.seen.clear();
            world.zone().clone_into(&mut self.zone);
        }
        // After zoning, the roster can arrive later than the first spawns.
        let Some(group) = world.group() else { return };
        self.roster = AdmissionRoster::Seen;
        let listed = |name: &str| group.members.iter().any(|m| m.eq_ignore_ascii_case(name));
        self.holds.retain(|(name, _)| listed(name));
        self.seen.retain(|name| listed(name));
        for name in &group.members {
            if !self.seen.iter().any(|n| n.eq_ignore_ascii_case(name))
                && world.group_member(name).is_some()
            {
                self.seen.push(name.clone());
            }
        }
    }

    /// The dead wake at their bind point. That is no crossing from here, so
    /// they count again only once they are back in sight.
    pub(super) fn forget_sighting(&mut self, name: &str) {
        self.holds.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        self.seen.retain(|n| !n.eq_ignore_ascii_case(name));
        self.checked_cleric = None;
        self.heard.retain(|s| match s.kind {
            Kind::Ready => false,
            Kind::AtWatch => !s.member.name.eq_ignore_ascii_case(name),
            _ => true,
        });
    }

    pub(super) fn receive(
        &mut self,
        world: &ClientWorld,
        update: &WorldUpdate,
        now: Instant,
        agents: &[String],
    ) {
        // An empty entry profile can report a disband before the roster
        // arrives. Only a group seen in this admission can have ended.
        if let WorldUpdate::Game(super::WorldEvent::Group(
            GroupUpdate::Disbanded | GroupUpdate::Left { .. } | GroupUpdate::Members { .. },
        )) = update
            && matches!(self.roster, AdmissionRoster::Seen)
            && world.group().is_none()
        {
            self.holds.clear();
        }
        if matches!(
            update,
            WorldUpdate::Game(super::WorldEvent::Spawns(_) | super::WorldEvent::Group(_))
                | WorldUpdate::Connection(_)
        ) {
            self.observe(world);
        }
        let WorldUpdate::Chat(line) = update else {
            // An intervening leave or death invalidates even a same-name rejoin.
            if !self.heard.is_empty() || !self.unmatched.is_empty() || !self.speech.is_empty() {
                self.refresh(&roster(world), now);
            }
            return;
        };
        if let Some(AgentEvent::Chat {
            channel,
            sender,
            text,
        }) = eq_client_agent::displayed_chat(world, line)
        {
            // A zone line removes the spawn but leaves the roster name.
            let words = text.trim().trim_end_matches(['!', '.', ',']);
            let listed = || {
                world.group().is_some_and(|group| {
                    group
                        .members
                        .iter()
                        .filter(|name| name.eq_ignore_ascii_case(&sender))
                        .count()
                        == 1
                })
            };
            if channel == ChatChannel::Group
                && PHRASES
                    .iter()
                    .any(|p| p.kind == Kind::Zoned && words.eq_ignore_ascii_case(p.words))
            {
                // The group window excludes self. An echo must never replace
                // our own Sent state, even if another member speaks too.
                if self.crossing != CrossingCall::Sent
                    && (world.in_world() || world.is_dead())
                    && self.zone == world.zone()
                    && self.seen.iter().any(|n| n.eq_ignore_ascii_case(&sender))
                    && world.group_member(&sender).is_none()
                    && (self.retreat_call != RetreatCall::Quiet
                        || self.person_crossing_until.is_some_and(|until| now < until)
                        || agents.iter().any(|n| n.eq_ignore_ascii_case(&sender)))
                    && listed()
                {
                    self.crossing = CrossingCall::Heard;
                }
                return;
            }
            self.listen(&roster(world), channel, &sender, &text, now);
            // Group chat reaches other zones. Only a person's explicit
            // hold or release needs no visible speaker here.
            if channel == ChatChannel::Group
                && !agents.iter().any(|n| n.eq_ignore_ascii_case(&sender))
                && listed()
            {
                self.pull_order(&sender, words, now);
            }
        }
    }

    // Inferred camp rule. A hold is independent of mana and AFK. Even
    // an optional member can stop the next departure.
    fn pull_order(&mut self, from: &str, words: &str, now: Instant) {
        let index = self
            .holds
            .iter()
            .position(|(n, _)| n.eq_ignore_ascii_case(from));
        match words.to_ascii_lowercase().as_str() {
            "hold" | "hold up" | "hold on" | "hold pulls" | "wait" | "not ready" | "one sec"
            | "1 sec" | "sec" => {
                // Said again, it needs a new question before a yes counts.
                if let Some(i) = index {
                    self.holds[i].1 = now;
                } else {
                    self.holds.push((from.to_owned(), now));
                }
                self.heard
                    .retain(|s| s.kind != Kind::Ready || !s.member.name.eq_ignore_ascii_case(from));
                self.check = None;
                self.asking = false;
            }
            answer @ ("ready" | "rdy" | "go" | "back" | "ok pull" | "yes" | "yep" | "y") => {
                if let Some(i) = index
                    && (!matches!(answer, "yes" | "yep" | "y")
                        || self.asked_hold.is_some_and(|asked| asked > self.holds[i].1))
                {
                    self.holds.swap_remove(i);
                }
            }
            _ => {}
        }
    }

    fn listen(
        &mut self,
        members: &[Member],
        channel: ChatChannel,
        from: &str,
        line: &str,
        now: Instant,
    ) {
        if channel != ChatChannel::Group {
            return;
        }
        let mut matches = members.iter().filter(|m| m.name.eq_ignore_ascii_case(from));
        let Some(member) = matches.next() else { return };
        if matches.next().is_some() {
            return;
        }
        // A whole group line can change away status. Other speech counts
        // for the idle clock only. Keep at most one update per member.
        let words = line
            .trim()
            .trim_end_matches(['!', '.', ','])
            .to_ascii_lowercase();
        let yes = matches!(words.as_str(), "yes" | "yep" | "y" | "rdy");
        let recovered = yes && self.asked_mana.contains(&member.binding);
        let status = match words.as_str() {
            "afk" | "brb" => Some(true),
            "ready" | "back" => Some(false),
            _ if recovered
                || yes
                    && self
                        .asked_tank
                        .is_some_and(|(key, _)| key == member.binding) =>
            {
                Some(false)
            }
            _ => None,
        };
        let signal = parse(member, channel, line, now);
        let mana = match signal.as_ref().map(|s| s.kind) {
            Some(Kind::Low) => Some((true, now)),
            Some(Kind::Ready) => Some((false, now)),
            _ => recovered.then_some((false, now)),
        };
        if mana.is_some() {
            self.asked_mana.retain(|key| *key != member.binding);
        }
        self.speech.retain(|s| members.contains(&s.member));
        if let Some(s) = self.speech.iter_mut().find(|s| s.member == *member) {
            s.away = status.or(s.away);
            s.mana = mana.or(s.mana);
        } else {
            self.speech.push(Speech {
                member: member.clone(),
                away: status,
                mana,
            });
        }
        if let Some(signal) = signal {
            self.accept(signal);
        } else {
            if self.unmatched.len() == 8 {
                self.unmatched.pop_front();
            }
            self.unmatched
                .push_back((member.clone(), now, line.chars().take(160).collect()));
        }
    }

    fn accept(&mut self, signal: Signal) {
        // A check is a question. It cannot clear the sender's last low.
        if signal.argument.is_some() && signal.kind != Kind::Incoming {
            return;
        }
        if signal.origin == Origin::Interpreted {
            eprintln!(
                "interpreted group signal {:?} from roster place {}",
                signal.kind, signal.member.place
            );
        }
        if signal.kind == Kind::Ready {
            self.awaiting
                .retain(|n| !n.eq_ignore_ascii_case(&signal.member.name));
        }
        if signal.kind == Kind::Run {
            // A valid order takes effect even if the caller dies in the
            // same event drain. It also cancels a pending echo.
            self.retreat_call = RetreatCall::Heard;
            self.person_crossing_until = Some(signal.heard + PERSON_CROSSING);
        }
        self.heard.retain(|s| {
            s.member != signal.member || (s.kind != signal.kind && signal.closes != Some(s.kind))
        });
        self.heard.push(signal);
    }

    fn outgoing(
        &mut self,
        now: Instant,
        percent: Option<u8>,
        band: (u8, u8),
        pulling: bool,
        readiness: Option<bool>,
    ) -> Option<Kind> {
        if let Some(value) = percent {
            self.low = value < if self.low { band.1 } else { band.0 };
        }
        let age = self
            .last_line
            .map_or(Duration::MAX, |at| now.saturating_duration_since(at));
        match &self.incoming {
            Some(PullLine::Pending(_, until)) if pulling && now < *until => {
                return Some(Kind::Incoming);
            }
            Some(PullLine::Cancel(until)) if now < *until => return Some(Kind::CancelPull),
            Some(PullLine::Sent) if pulling => {}
            _ => self.incoming = None,
        }
        if age < SPACING {
            return None;
        }
        if let Some(ready) = readiness {
            return Some(if percent.is_some() && self.low {
                Kind::Low
            } else if ready {
                Kind::Ready
            } else {
                Kind::NotReady
            });
        }
        if self
            .heard
            .iter()
            .any(|s| s.kind == Kind::Check && now < s.expires)
        {
            return percent.map(|_| if self.low { Kind::Low } else { Kind::Ready });
        }
        if let Some(role) = self.roles.pending {
            return Some(role);
        }
        if (self.ask_hold.is_some()
            || self.ask_tank.is_some()
            || self.ask_healer.is_some()
            || self.low_question.is_some())
            && !pulling
        {
            return Some(Kind::ReadyCheck);
        }
        if self.asking
            && !pulling
            && self
                .unanswered
                .is_none_or(|at| now.saturating_duration_since(at) >= REPEAT)
        {
            return Some(Kind::Check);
        }
        percent?;
        if self.low && !pulling && (self.announced != Some(Kind::Low) || age >= REPEAT) {
            return Some(Kind::Low);
        }
        (!self.low && (self.restored || self.announced == Some(Kind::Low))).then_some(Kind::Ready)
    }

    fn sent(&mut self, kind: Kind, now: Instant) {
        self.last_line = Some(now);
        if kind == Kind::AtWatch {
            self.at_watch = Some(now);
        } else if kind == Kind::Run {
            self.retreat_call = RetreatCall::Sent;
        } else if kind == Kind::Zoned {
            self.crossing = CrossingCall::Sent;
        } else if kind == Kind::Incoming {
            self.incoming = Some(PullLine::Sent);
        } else if kind == Kind::CancelPull {
            self.incoming = None;
        } else if matches!(kind, Kind::Tanking | Kind::Pulling) {
            self.roles.said_tank |= kind == Kind::Tanking;
            self.roles.said_pull |= kind == Kind::Pulling;
            self.roles.pending = None;
        } else if kind == Kind::ReadyCheck {
            if self.ask_hold.take().is_some() {
                self.asked_hold = Some(now);
            }
            if !self.ask_mana.is_empty() {
                self.asked_mana = std::mem::take(&mut self.ask_mana);
            }
            if self.low_question.take().is_some() {
                self.asked_low = Some(now);
            }
            if self.ask_healer.take().is_some() {
                self.asked_healer = Some(now);
            }
            if let Some(key) = self.ask_tank.take() {
                self.asked_tank = Some((key, now));
            }
        } else if kind == Kind::Check {
            self.asking = false;
            self.check = Some(now);
            self.unanswered = Some(now);
        } else {
            self.heard.retain(|s| s.kind != Kind::ReadyCheck);
            if kind == Kind::NotReady {
                return;
            }
            if kind == Kind::Ready {
                self.restored = false;
            }
            self.announced = Some(kind);
            self.heard.retain(|s| s.kind != Kind::Check);
        }
    }

    #[cfg(test)]
    fn permits(
        &mut self,
        now: Instant,
        hard: bool,
        essential: &[(&str, bool)],
        members: &[Member],
    ) -> bool {
        self.mana_wait(now, hard, essential, members).is_none()
    }

    fn mana_wait(
        &mut self,
        now: Instant,
        hard: bool,
        essential: &[(&str, bool)],
        members: &[Member],
    ) -> Option<Wait> {
        self.refresh(members, now);
        if essential.is_empty() {
            return None;
        }
        let mut any_caster = false;
        let mut silent_agent = false;
        let mut silent_person = false;
        let mut low = None;
        for &(name, agent) in essential {
            let Some(member) = members.iter().find(|m| m.name.eq_ignore_ascii_case(name)) else {
                self.check = None;
                self.asking = false;
                return Some(Wait::new("caster_missing"));
            };
            if !member.caster {
                continue;
            }
            any_caster = true;
            let status = self
                .heard
                .iter()
                .find(|s| s.member == *member && matches!(s.kind, Kind::Low | Kind::Ready));
            if status.is_some_and(|s| s.kind == Kind::Low) {
                low.get_or_insert(member.binding.0);
            }
            let window = if agent { AGENT_ANSWERS } else { PERSON_ANSWERS };
            if !self
                .check
                .is_some_and(|at| status.is_some_and(|s| s.heard >= at && s.heard <= at + window))
            {
                silent_agent |= agent;
                silent_person |= !agent;
            }
        }
        // Whoever is low says "ready" unasked, so asking again only fills
        // the chat.
        if !hard || !any_caster || low.is_some() {
            self.check = None;
            self.asking = false;
            self.unanswered = self.unanswered.filter(|_| low.is_none());
            return low.map(|id| Wait::actor("low_mana", id));
        }
        let Some(start) = self.check else {
            self.asking = true;
            return Some(Wait::new("mana_check"));
        };
        let age = now.saturating_duration_since(start);
        if silent_agent && age < AGENT_ANSWERS || silent_person && age < PERSON_ANSWERS {
            return Some(Wait::new("mana_check"));
        }
        self.check = None;
        if !silent_agent {
            self.unanswered = None;
        }
        // An old answer counts for nothing when the group was not ready to
        // go until now.
        (silent_agent || age >= AGENT_ANSWERS + PERSON_ANSWERS).then(|| Wait::new("mana_check"))
    }
}

impl Host {
    /// Only the transition home queues the call. Discard it if the pull ends first.
    pub(crate) fn announce_pull(&mut self, id: u16, now: Instant) {
        if let Some(spawn) = self.world.spawn(id) {
            let name = eq_client_core::entities::display_name(&spawn.state.name);
            let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            self.signals.incoming = Some(PullLine::Pending(
                name.chars().take(80).collect(),
                now + SPACING,
            ));
        }
    }

    pub(crate) fn cancel_pull_call(&mut self, now: Instant) {
        // A withdrawal before the warning reached the outbox needs no reply.
        self.signals.incoming = matches!(self.signals.incoming, Some(PullLine::Sent))
            .then_some(PullLine::Cancel(now + SPACING));
    }

    pub(crate) fn heard_zoned(&self) -> bool {
        self.signals.crossing == CrossingCall::Heard
    }

    pub(crate) fn said_zoned(&self) -> bool {
        self.signals.crossing == CrossingCall::Sent
    }

    pub(crate) fn heard_run(&self) -> bool {
        self.signals.retreat_call == RetreatCall::Heard
    }

    pub(crate) fn clear_run(&mut self) {
        self.signals.person_crossing_until = None;
        self.signals.retreat_call = RetreatCall::Quiet;
        self.signals.crossing = CrossingCall::Quiet;
        self.signals.incoming = None;
    }

    /// Keep the original minute and allow a late report just after a long fight.
    pub(crate) fn finish_retreat_calls(&mut self, now: Instant) {
        let until = self.signals.person_crossing_until;
        self.clear_run();
        self.signals.person_crossing_until = until.map(|at| at.max(now + Duration::from_secs(10)));
    }

    pub(crate) fn announce_run(&mut self, now: Instant) {
        self.signals.retreat_call = RetreatCall::Pending;
        self.signals.person_crossing_until = Some(now + PERSON_CROSSING);
    }

    pub(crate) fn heard_pulling(&self, name: &str, now: Instant) -> bool {
        self.signals.heard.iter().any(|s| {
            s.kind == Kind::Pulling && now < s.expires && s.member.name.eq_ignore_ascii_case(name)
        })
    }

    pub(crate) fn heard_at_watch(&self, key: (u16, u64), now: Instant) -> bool {
        self.signals
            .heard
            .iter()
            .any(|s| s.kind == Kind::AtWatch && s.member.binding == key && now < s.expires)
    }

    pub(crate) fn said_at_watch(&self, now: Instant) -> bool {
        self.signals
            .at_watch
            .is_some_and(|at| now.saturating_duration_since(at) < REPEAT)
    }

    pub(crate) fn announce_roles(&mut self, tank: bool, pull: bool) {
        let signals = &mut self.signals;
        if !pull {
            signals.roles.said_pull = false;
            signals.asking = false;
            signals.incoming = None;
        }
        signals.roles.pending = if pull && !signals.roles.said_pull {
            Some(Kind::Pulling)
        } else if tank && !signals.roles.said_tank {
            Some(Kind::Tanking)
        } else {
            None
        };
    }

    pub(crate) fn ask_for_mana(&mut self) {
        self.signals.asking = true;
    }

    /// Nobody asks a healer who is still out of sight, or one who just
    /// said "low mana" and will say "ready" unasked.
    pub(crate) fn should_ask_for_spells(&self, name: &str) -> bool {
        self.waiting_for_spells(name)
            && self.world.group_member(name).is_some()
            && !self
                .signals
                .heard
                .iter()
                .any(|s| s.kind == Kind::Low && s.member.name.eq_ignore_ascii_case(name))
    }

    pub(crate) fn waiting_for_spells(&self, name: &str) -> bool {
        self.signals
            .awaiting
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
    }

    pub(crate) fn group_line(&mut self, now: Instant, pulling: bool) -> bool {
        // All members have considered this batch before sending a group line.
        self.signals.speech.clear();
        if self.pull_world(now).is_none() || self.world.group().is_none() {
            return false;
        }
        if !self.signals.heard.is_empty() || !self.signals.unmatched.is_empty() {
            self.signals.refresh(&roster(&self.world), now);
        }
        if self.retreat.across() {
            return !self.said_zoned() && self.send_signal(Kind::Zoned, now);
        }
        if self.retreat.called() {
            return self.signals.retreat_call == RetreatCall::Pending
                && self.send_signal(Kind::Run, now);
        }
        if self.recovery.pending() || self.lost_heal() {
            return false;
        }
        if self.retreat.call_at_watch()
            && !self.said_at_watch(now)
            && self
                .signals
                .last_line
                .is_none_or(|at| now.saturating_duration_since(at) >= SPACING)
        {
            return self.send_signal(Kind::AtWatch, now);
        }
        // A fight can start while the question waits for chat spacing.
        // Reconsider it after combat in case the healer says ready meanwhile.
        if self.signals.asking
            && self
                .camp_member(now)
                .is_some_and(|me| self.camp_fighting(&me, now))
        {
            self.signals.asking = false;
        }
        let band = (self.options.rest_below(), self.options.rest_until());
        let readiness = self.readiness_reply(now, pulling);
        let Some(kind) = self
            .signals
            .outgoing(now, self.mana.percent, band, pulling, readiness)
        else {
            return false;
        };
        if kind == Kind::Ready && self.preparing_buffs(now) {
            return false;
        }
        self.send_signal(kind, now)
    }

    // Only a person's question needs a reply. Recheck at send time in
    // case a fight started while waiting for chat spacing.
    fn readiness_reply(&self, now: Instant, pulling: bool) -> Option<bool> {
        use eq_client_core::resources::ManaAttribute;
        self.signals.heard.iter().find(|s| {
            s.kind == Kind::ReadyCheck
                && !self
                    .agents
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&s.member.name))
        })?;
        let class = self.world.player()?.class;
        let known = match class.and_then(ManaAttribute::for_class) {
            Some(ManaAttribute::None) => true,
            Some(_) => self.mana.percent.is_some(),
            None => false,
        };
        Some(
            known
                && !pulling
                && self.ready_to_pull(now)
                // An attacker on its way in still keeps the group busy.
                && self.camp_threats(now).next().is_none()
                && self.cast.is_none()
                && !self.world.is_stunned()
                && !self.world.is_unconscious(),
        )
    }

    fn send_signal(&mut self, kind: Kind, now: Instant) -> bool {
        let Some(row) = PHRASES.iter().find(|row| row.kind == kind) else {
            return false;
        };
        let text = match &self.signals.incoming {
            Some(PullLine::Pending(name, _)) if row.argument && !name.is_empty() => {
                format!("{} {name}", row.words)
            }
            _ => row.words.to_owned(),
        };
        // Compare the whole line, even across an intervening call about another creature.
        let urgent = matches!(
            kind,
            Kind::Run | Kind::Incoming | Kind::CancelPull | Kind::Zoned
        );
        if urgent {
            let recent = &mut self.signals.recent_urgent;
            recent.retain(|(at, _)| now.saturating_duration_since(*at) < SPACING);
            if recent.iter().any(|(_, line)| *line == text) {
                return false;
            }
        }
        let Some(commands) = self.commands(now) else {
            return false;
        };
        let remember = urgent.then(|| text.clone());
        let action = SocialAction::Chat {
            channel: row.channel,
            target: None,
            text,
        };
        let Ok(command) = commands.command(&self.world, CombatRequest::Social(action)) else {
            return false;
        };
        self.queue.sample(&self.world, &self.motion, now);
        if self.queue.deliver(&self.world, command.clone()).is_err() {
            return false;
        }
        if let Some(agent) = self.controller.as_mut() {
            agent.external_sent(&self.world, &command);
        }
        if let Some(line) = remember {
            self.signals.recent_urgent.push((now, line));
        }
        if kind == Kind::Ready && self.signals.restored {
            eprintln!("slot {} reported ready after spell recovery", self.slot);
        }
        self.signals.sent(kind, now);
        true
    }

    pub(crate) fn finish_pull_calls(
        &mut self,
        incoming: Option<(u16, u64)>,
        help_until: Option<((u16, u64), Instant)>,
    ) {
        self.signals.heard.retain_mut(|s| {
            if s.kind == Kind::Help
                && let Some((key, until)) = help_until
                && s.member.binding == key
            {
                // Neither another step beside the puller nor a late arrival
                // can extend the first deadline.
                s.expires = s.expires.min(until);
            }
            s.kind != Kind::Incoming || Some(s.member.binding) == incoming
        });
    }

    pub(crate) fn pull_calls(&self, key: (u16, u64), now: Instant) -> PullCalls {
        let mut calls = PullCalls::default();
        for s in &self.signals.heard {
            if s.member.binding == key && now < s.expires {
                match s.kind {
                    Kind::Incoming | Kind::Ready => {
                        calls.incoming |= s.kind == Kind::Incoming;
                        calls.resumed = Some(s.heard);
                    }
                    Kind::Help => calls.help = true,
                    _ => {}
                }
            }
        }
        calls
    }

    pub(crate) fn person_speech(&mut self, key: (u16, u64)) -> Option<Reply> {
        let speech = &mut self.signals.speech;
        let i = speech.iter().position(|s| s.member.binding == key)?;
        let s = speech.swap_remove(i);
        Some(Reply {
            caster: s.member.caster,
            away: s.away,
            mana: s.mana,
        })
    }

    pub(super) fn called_low(&self) -> bool {
        self.signals.announced == Some(Kind::Low)
    }

    pub(crate) fn pull_holder(&self) -> super::Wait {
        self.signals
            .holds
            .first()
            .map_or(super::Wait::new("hold"), |(name, _)| {
                self.member_wait("hold", name)
            })
    }

    pub(crate) fn pulls_held(&mut self, now: Instant, pulling: bool) -> bool {
        let s = &mut self.signals;
        s.ask_hold = s.holds.iter().map(|&(_, since)| since).find(|&since| {
            pulling
                && now.saturating_duration_since(since) >= Duration::from_secs(90)
                && s.asked_hold.is_none_or(|at| {
                    at < since || now.saturating_duration_since(at) >= Duration::from_secs(180)
                })
        });
        !s.holds.is_empty()
    }

    pub(crate) fn ask_after_low(
        &mut self,
        key: (u16, u64),
        since: Instant,
        now: Instant,
        spacing: Duration,
    ) {
        if self
            .signals
            .asked_low
            .is_none_or(|at| at < since || now.saturating_duration_since(at) >= spacing)
        {
            self.signals.low_question = Some(since);
            self.signals.ask_mana.push(key);
        }
    }

    pub(crate) fn healer_question(
        &mut self,
        question: Option<((u16, u64), Duration)>,
        now: Instant,
    ) {
        self.signals.low_question = None;
        self.signals.ask_mana.clear();
        let question = question.filter(|&(_, gap)| {
            self.signals
                .asked_healer
                .is_none_or(|last| now.saturating_duration_since(last) >= gap)
        });
        self.signals.ask_mana.extend(question.map(|(key, _)| key));
        self.signals.ask_healer = question.map(|_| now);
    }

    pub(crate) fn healer_answered(&mut self) {
        self.signals.asked_healer = None;
    }

    pub(crate) fn tank_answered(&mut self) {
        self.signals.asked_tank = None;
    }

    pub(crate) fn ask_tank(&mut self, tank: Option<(u16, u64)>, now: Instant, spacing: Duration) {
        self.signals.ask_tank = tank.filter(|key| {
            self.signals.asked_tank.is_none_or(|(asked, last)| {
                asked != *key || now.saturating_duration_since(last) >= spacing
            })
        });
    }

    #[cfg(test)]
    pub(crate) fn mana_gate(&mut self, plan: &Plan, hard: bool, now: Instant) -> bool {
        self.mana_wait(plan, hard, now).is_none()
    }

    pub(crate) fn mana_wait(&mut self, plan: &Plan, hard: bool, now: Instant) -> Option<Wait> {
        if self.controller.as_ref().is_some_and(|agent| {
            matches!(agent.goal(), eq_client_agent::GoalDirective::Rest { .. })
        }) {
            return Some(Wait::new("resting"));
        }
        // The puller has only the roster and chat. Ask for a fresh ready
        // from the planned cleric before the first departure or after death.
        for (i, name) in self.agents.iter().enumerate() {
            if !plan.healer(u32::try_from(i + 1).unwrap_or_default()) || !plan.essential(i) {
                continue;
            }
            if let Some(member) = roster(&self.world)
                .into_iter()
                .find(|m| m.name.eq_ignore_ascii_case(name))
                && self
                    .world
                    .spawn(member.binding.0)
                    .is_some_and(|s| s.state.class == Some(2))
                && self.signals.checked_cleric != Some(member.binding)
            {
                if !self
                    .signals
                    .heard
                    .iter()
                    .any(|s| s.member == member && s.kind == Kind::Ready && now < s.expires)
                {
                    self.signals.asking = true;
                    return Some(Wait::actor("cleric_ready", member.binding.0));
                }
                self.signals.checked_cleric = Some(member.binding);
            }
        }
        let essential: Vec<_> = self
            .agents
            .iter()
            .enumerate()
            // A promoted tank checks its own rest directly. The roster
            // excludes the player, so it cannot answer itself.
            .filter(|(index, _)| *index != self.slot as usize - 1 && plan.essential(*index))
            .map(|(_, name)| (name.as_str(), true))
            .chain(
                plan.essential_players
                    .iter()
                    .filter(|name| !plan.is_healer_player(name))
                    .map(|name| (name.as_str(), false)),
            )
            .collect();
        self.signals
            .mana_wait(now, hard, &essential, &roster(&self.world))
    }
}

#[cfg(test)]
mod tests;
