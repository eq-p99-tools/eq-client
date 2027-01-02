//! One 20 Hz simulation and one 10 Hz batch. Only SDK workers and the
//! trajectory writer can block on their own queues.
pub(crate) mod camp;
pub(crate) mod score;
pub(crate) mod timing;
use crate::{
    Outcome,
    config::{Args, Launch},
    host::zone::ZoneCache,
    session::Session,
};
use eq_client_agent::{
    HostKind, InferenceLink, IpcError, LocalAgentOptions, OBS_SCHEMA_VERSION, PROTOCOL_VERSION,
    PolicyChoice, PolicyEvent, TickBatch, TrajectoryFileHeader, TrajectoryFrame, TrajectoryWriter,
};
use std::{
    thread,
    time::{Duration, Instant, SystemTime},
};

const FRAME: Duration = Duration::from_millis(50);
const POLL: Duration = Duration::from_millis(4);
const MAX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Output {
    pub(crate) decisions: Option<timing::Decisions>,
    pub(crate) scores: score::Scores,
    pub(crate) camps: crate::host::CampZones,
    pub(crate) members: crate::host::journal::Members,
    writer: Option<TrajectoryWriter>,
    missed: u64,
    spoken: bool,
    healer: Option<u32>,
    time_limit_slots: Vec<u32>,
    #[cfg(test)]
    pub(crate) recorded: Vec<(u32, u64)>,
}

impl Output {
    fn open(options: &LocalAgentOptions) -> Result<Self, &'static str> {
        let Some(path) = &options.record_trajectories else {
            return Ok(Self::default());
        };
        let started = SystemTime::UNIX_EPOCH
            .elapsed()
            .ok()
            .and_then(|duration| u64::try_from(duration.as_millis()).ok())
            .ok_or("invalid capture clock")?;
        let mut header = TrajectoryFileHeader::new(HostKind::Headless, started);
        header.debug_text_included = options.record_debug_text;
        let writer = TrajectoryWriter::create(path, header, MAX_BYTES)
            .map_err(|_| "cannot create new trajectory file")?;
        Ok(Self {
            writer: Some(writer),
            ..Self::default()
        })
    }

    pub fn record(&mut self, frame: Option<TrajectoryFrame>) {
        let Some(frame) = frame else { return };
        self.scores.decision(&frame);
        if self.healer == Some(frame.agent_id) || self.timed_out(frame.agent_id) {
            return;
        }
        #[cfg(test)]
        self.recorded.push((frame.agent_id, frame.tick_id));
        if let Some(writer) = &mut self.writer {
            // Submit even after a gap. The writer reports losses at shutdown.
            let _ = writer.submit(frame);
        }
    }

    pub fn timed_out(&self, slot: u32) -> bool {
        self.time_limit_slots.contains(&slot)
    }

    pub fn time_limit(&mut self, slot: u32, last: Option<TrajectoryFrame>) {
        self.record(last);
        self.time_limit_slots.push(slot);
    }

    pub fn missing_terminal(&mut self) {
        if self.writer.is_some() {
            self.missed += 1;
        }
    }

    fn finish(self) -> Outcome {
        let Some(writer) = self.writer else {
            return Ok(());
        };
        let timed: Vec<_> = self
            .time_limit_slots
            .into_iter()
            .filter(|slot| Some(*slot) != self.healer)
            .collect();
        let report = writer.finish_group(&timed, self.spoken);
        eprintln!(
            "recorded {} frames, lost {} frames and {} terminal observations",
            report.frames, report.lost, self.missed
        );
        if report.error.is_some() || report.lost != 0 || self.missed != 0 || report.frames == 0 {
            return Err("trajectory recording incomplete");
        }
        Ok(())
    }
}

struct Clock {
    next: Instant,
    phase: u64,
}

impl Clock {
    /// Skip missed frames. Never replay the same world to fill an interval.
    fn due(&mut self, now: Instant) -> Option<bool> {
        if now < self.next {
            return None;
        }
        let beat = self.phase.is_multiple_of(2);
        self.phase += 1;
        self.next += FRAME;
        if self.next <= now {
            self.next = now + FRAME;
        }
        Some(beat)
    }
}

pub(crate) fn run(args: &Args, launches: Vec<Launch>) -> Result<(), String> {
    let options = &launches.first().ok_or("no sessions")?.options;
    if let Some(path) = &options.record_trajectories {
        crate::host::journal::unused(path, launches.iter().map(|launch| launch.slot))?;
    }
    let mut cache = args.eq_dir.clone().map(ZoneCache::new);
    if let Some(zone) = args.camp_plan.as_ref().and_then(camp::Plan::escape_zone) {
        cache
            .as_mut()
            .ok_or("zone-line escape requires an installation")?
            .prepare_escape(zone)?;
    }
    let mut link = match options.policy {
        Some(PolicyChoice::Ipc(address)) => {
            Some(InferenceLink::new(address).map_err(|_| "cannot start inference transport")?)
        }
        _ => None,
    };
    let timing_file = if let (Some(service), Some(path)) = (&mut link, &args.ipc_timings) {
        let file = std::fs::File::create_new(path).map_err(|_| "cannot create IPC timing log")?;
        service.enable_timings();
        Some(file)
    } else {
        None
    };
    let report = args
        .run_report
        .as_ref()
        .map(|path| score::Report::new(path))
        .transpose()
        .map_err(|_| "cannot create run report")?;
    let mut output = Output::open(options)?;
    output.decisions = args
        .decision_timings
        .as_deref()
        .map(timing::Decisions::open)
        .transpose()?;
    output.scores = score::Scores::new(args.sessions);
    output.healer = args.camp_plan.as_ref().and_then(|plan| {
        launches
            .iter()
            .map(|launch| launch.slot)
            .find(|slot| plan.healer(*slot))
    });
    let mut sessions = Vec::with_capacity(launches.len());
    let mut result = drive(
        &mut sessions,
        launches.into_iter(),
        args,
        &mut cache,
        &mut link,
        &mut output,
    );
    for session in &mut sessions {
        session.stop();
    }
    for session in &mut sessions {
        if session.host.finish_actions(Instant::now()).is_err() {
            result = result.and(Err("incomplete class recording".into()));
        }
    }
    for session in sessions {
        let id = session.host.slot;
        eprintln!("{}", session.host.pause_summary());
        match session.finish() {
            Ok(()) => eprintln!("slot {id} ended (logout confirmed)"),
            Err(reason) => {
                eprintln!("slot {id} ended ({reason})");
                result = result.and(Err("one or more sessions failed".into()));
            }
        }
    }
    if let Some(log) = output.decisions.take() {
        result = result.and(log.finish().map_err(str::to_owned));
    }
    if let (Some(mut service), Some(file)) = (link, timing_file) {
        result = result.and(
            service
                .write_timings(std::io::BufWriter::new(file))
                .map_err(|_| "IPC timing log incomplete".into()),
        );
    }
    if let Some(file) = report {
        result = result.and(
            file.publish(&output.scores)
                .map_err(|_| "run report incomplete".to_owned()),
        );
    }
    result.and(output.finish().map_err(str::to_owned))
}

/// Advance the queue only after the last worker reached a live admission
/// or ended. A pending login never parks the other sessions.
pub(crate) fn next_login(
    pending: &mut std::vec::IntoIter<Launch>,
    last: Option<&crate::host::Host>,
) -> Option<Launch> {
    if last.is_some_and(|host| !host.login_finished()) {
        return None;
    }
    pending.next()
}

pub(crate) fn prepare_frame(
    sessions: &mut [Session],
    args: &Args,
    pull: &mut camp::Pull,
    cache: &mut Option<ZoneCache>,
    output: &mut Output,
    now: Instant,
) -> Result<(), String> {
    // Only a planned pull can supply a tag. A hit on an ordinary
    // return from combat must still switch the member back to fighting.
    if args.camp_plan.is_none() {
        for session in &mut *sessions {
            session.host.swings.clear();
        }
    }
    let orders = args
        .camp_plan
        .as_ref()
        .map(|plan| pull.coordinate(plan, sessions, now))
        .transpose();
    if let (Ok(Some(_)), Some(plan)) = (&orders, &args.camp_plan) {
        for session in &mut *sessions {
            let host = &mut session.host;
            output.spoken |= host.plan_line(plan, now, pull.in_flight(host.slot));
        }
    }
    if orders.is_err() {
        for session in &mut *sessions {
            session.host.end_group_run(now);
        }
    }
    let fighting =
        args.group && crate::host::Host::group_under_attack(sessions.iter().map(|s| &s.host), now);
    for session in &mut *sessions {
        session.host.prepare_ordered(
            cache.as_mut(),
            now,
            output,
            fighting,
            orders.as_ref().ok().and_then(Option::as_ref),
        );
    }
    if let Some(cache) = cache {
        cache.finish_frame(sessions);
    }
    orders.map(|_| ())
}

fn drive(
    sessions: &mut Vec<Session>,
    mut pending: std::vec::IntoIter<Launch>,
    args: &Args,
    cache: &mut Option<ZoneCache>,
    link: &mut Option<InferenceLink>,
    output: &mut Output,
) -> Result<(), String> {
    let duration = Duration::from_secs(args.seconds);
    let mut result = Ok(());
    let mut clock = Clock {
        next: Instant::now(),
        phase: 0,
    };
    let mut batch_id = 0;
    let mut pull = camp::Pull::default();
    let mut setup = crate::group::diagnostics::Setup::new(pending.as_slice());
    loop {
        if let Some(launch) = next_login(&mut pending, sessions.last().map(|s| &s.host)) {
            let id = launch.slot;
            match Session::launch(launch, duration, Instant::now()) {
                Ok(mut session) => {
                    if let Some(plan) = args.camp_plan.as_ref().filter(|plan| plan.healer(id)) {
                        session
                            .host
                            .configure_healer(plan.heal_limits(), plan.tank_player.clone());
                    }
                    session.host.attach(
                        cache.as_ref(),
                        link.as_ref().is_some_and(InferenceLink::ready),
                    );
                    sessions.push(session);
                }
                Err(reason) => {
                    eprintln!("slot {id} ended before login ({reason})");
                    result = Err("one or more sessions failed".into());
                }
            }
        }
        let frame = clock.due(Instant::now());
        for session in sessions.iter_mut() {
            session.drain(Instant::now(), output);
        }
        let now = Instant::now();
        if frame.is_some() {
            result = result.and(prepare_frame(sessions, args, &mut pull, cache, output, now));
        }
        for session in sessions.iter_mut() {
            if session.host.done() {
                session.host.close(Instant::now(), output);
                session.stop();
            }
        }
        if !sessions.is_empty() || pending.len() == 0 {
            setup.report(sessions.iter().map(|s| &s.host), |slot, reason| {
                eprintln!("slot {slot} missing at group setup ({reason})");
            });
        }
        // Stop the shared queue only once the last slot is finished
        // recording. Joining the writer still happens off the decision loop.
        if pending.len() == 0
            && sessions
                .iter()
                .all(|s| s.host.done() || output.timed_out(s.host.slot))
            && let Some(writer) = &mut output.writer
        {
            writer.stop();
        }
        if pending.len() == 0 && sessions.iter().all(|s| s.host.done()) {
            return result;
        }
        if pending.len() == 0
            && result.is_ok()
            && frame.is_some()
            && sessions.iter().all(|s| s.host.group_ready())
        {
            let start = Instant::now();
            setup.complete();
            for session in &mut *sessions {
                session.host.start_group_run(start, output);
            }
            eprintln!("all slots confirmed the group roster, starting the run clock");
        }
        if let Some(service) = link {
            poll(service, sessions, output);
        }
        if frame == Some(true) {
            batch_id += 1;
            submit(batch_id, sessions, link.as_mut(), output);
        }
        let mut wake = clock.next;
        for session in sessions.iter_mut() {
            let now = Instant::now();
            if let Some(stop) = session.host.motion_wake(now, frame.map(|_| clock.next)) {
                wake = wake.min(stop);
            }
            if frame.is_some() {
                session.host.advance(now);
            }
        }
        thread::park_timeout(wake.saturating_duration_since(Instant::now()).min(POLL));
    }
}

fn submit(
    id: u64,
    sessions: &mut [Session],
    link: Option<&mut InferenceLink>,
    output: &mut Output,
) {
    let steps = sessions
        .iter_mut()
        .filter_map(|s| s.host.decide(Instant::now(), None, output))
        .collect();
    let Some(link) = link.filter(|link| link.ready()) else {
        return;
    };
    let batch = TickBatch {
        protocol_version: PROTOCOL_VERSION,
        schema_version: OBS_SCHEMA_VERSION,
        batch_tick_id: id,
        steps,
    };
    if let Err(reason) = link.send(Instant::now(), &batch) {
        for step in &batch.steps {
            if let Some(session) = sessions.iter_mut().find(|s| s.host.slot == step.agent_id) {
                session.host.send_failed(step);
            }
        }
        if !matches!(reason, IpcError::Busy) {
            disconnect(sessions, Instant::now());
        }
    }
}

fn disconnect(sessions: &mut [Session], now: Instant) {
    for session in sessions {
        session.host.disconnected(now);
    }
}

fn poll(link: &mut InferenceLink, sessions: &mut [Session], output: &mut Output) {
    for _ in 0..8 {
        let now = Instant::now();
        match link.poll(now) {
            None => break,
            Some(PolicyEvent::Disconnected(_)) => {
                disconnect(sessions, now);
                break;
            }
            Some(PolicyEvent::Connected) => {
                for session in sessions.iter_mut() {
                    session.host.connected();
                }
            }
            Some(PolicyEvent::Replies(batch)) => {
                link.dispatch_replies(batch, |reply| {
                    let Some(slot) = sessions.iter_mut().find(|s| s.host.slot == reply.agent_id)
                    else {
                        return false;
                    };
                    slot.drain(Instant::now(), output);
                    slot.host.apply_reply(Instant::now(), reply, output)
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movement_runs_twice_per_decision_without_catching_up_after_a_stall() {
        let now = Instant::now();
        let mut clock = Clock {
            next: now,
            phase: 0,
        };
        for (ms, want) in [
            (0, Some(true)),
            (49, None),
            (50, Some(false)),
            (99, None),
            (100, Some(true)),
            (710, Some(false)),
            (710, None),
            (760, Some(true)),
        ] {
            assert_eq!(clock.due(now + Duration::from_millis(ms)), want);
        }
    }
}
