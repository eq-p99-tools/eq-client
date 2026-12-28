use super::{Host, action, model};
use crate::{
    ActionBatch, AgentController, InferenceLink, OBS_SCHEMA_VERSION, PROTOCOL_VERSION, PolicyEvent,
    TickBatch, encode_frame,
};
use std::{
    io::{self, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Freeze the simulation clock while the loopback socket catches up.
fn event(agent: &mut AgentController, link: &mut InferenceLink, now: Instant) -> PolicyEvent {
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(event) = agent.poll_policy(now, link) {
            return event;
        }
        assert!(Instant::now() < limit, "no policy event");
        std::thread::yield_now();
    }
}

impl Log {
    fn output(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn reply(
        &self,
        agent: &mut AgentController,
        link: &mut InferenceLink,
        now: Instant,
        reason: &str,
    ) {
        let limit = Instant::now() + Duration::from_secs(2);
        let before = self.output().len();
        while self.output().len() == before {
            assert!(agent.poll_policy(now, link).is_none());
            assert!(Instant::now() < limit, "{}", self.output());
            std::thread::yield_now();
        }
        assert!(
            self.output()[before..].contains(reason),
            "{}",
            self.output()
        );
    }
}

fn connect(agent: &mut AgentController, now: Instant) -> (InferenceLink, TcpStream) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut link = InferenceLink::new(listener.local_addr().unwrap()).unwrap();
    assert!(matches!(
        event(agent, &mut link, now),
        PolicyEvent::Connected
    ));
    (link, listener.accept().unwrap().0)
}

#[test]
fn takeover_and_expiry_have_distinct_reply_traces() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    // Other tests can register these same callsites on threads without a
    // subscriber. Keep both dispatchers visible to tracing's interest cache.
    let _other = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    for (ms, manual, reason) in [
        (80, true, Some("taken_over")),
        (81, false, Some("expired")),
        (81, true, Some("expired")),
        (80, false, None),
        (120, false, Some("replaced")),
    ] {
        check_reply(&log, ms, manual, reason);
    }
}

fn check_reply(log: &Log, ms: u64, manual: bool, reason: Option<&str>) {
    log.0.lock().unwrap().clear();
    let (mut host, mut agent) = Host::new(Some(model()));
    let start = host.context.stamp.created;
    let at = |delay| start + Duration::from_millis(delay);
    let (mut link, mut peer) = connect(&mut agent, start);
    agent.arm(0);
    let step = agent.beat(host.frame(0)).unwrap().request.unwrap();
    let mut request = TickBatch {
        protocol_version: PROTOCOL_VERSION,
        schema_version: OBS_SCHEMA_VERSION,
        batch_tick_id: 7,
        steps: vec![step.clone()],
    };
    agent.send_policy(start, &mut link, &request).unwrap();
    assert!(log.output().contains(&format!(
        "Agent request tick={} epoch={}",
        step.tick_id, step.control_epoch
    )));
    request.batch_tick_id += 1;
    if manual {
        assert!(agent.manual_input(20));
        assert!(agent.beat(host.frame(20)).unwrap().request.is_none());
        request.steps.clear();
        agent.send_policy(at(20), &mut link, &request).unwrap();
        assert!(!agent.manual_input(21));
    } else if reason == Some("replaced") {
        request.steps[0] = agent.beat(host.frame(100)).unwrap().request.unwrap();
        agent.send_policy(at(100), &mut link, &request).unwrap();
    }
    let epoch = agent.timeline.control_epoch();
    let mut reply = ActionBatch {
        protocol_version: PROTOCOL_VERSION,
        schema_version: OBS_SCHEMA_VERSION,
        batch_tick_id: 7,
        actions: vec![action(&step)],
    };
    let bytes = encode_frame(&reply).unwrap();
    peer.write_all(&bytes).unwrap();
    if manual {
        log.reply(&mut agent, &mut link, at(ms), reason.unwrap());
        peer.write_all(&bytes).unwrap();
        log.reply(
            &mut agent,
            &mut link,
            at(2000),
            "reason=\"duplicate\" elapsed_us=2000000",
        );
        agent.arm(2100);
        assert!(agent.beat(host.frame(2100)).unwrap().request.is_none());
        assert!(!log.output().contains("Agent handback"));
        assert!(agent.beat(host.frame(2200)).unwrap().request.is_some());
        peer.write_all(&bytes).unwrap();
        log.reply(
            &mut agent,
            &mut link,
            at(5000),
            "reason=\"duplicate\" elapsed_us=5000000",
        );
    } else if reason != Some("replaced") {
        let PolicyEvent::Replies(mut replies) = event(&mut agent, &mut link, at(ms)) else {
            panic!("missing matching reply");
        };
        let accepted = agent
            .reply(host.frame(ms), replies.actions.pop().unwrap())
            .unwrap();
        assert_eq!(accepted, reason.is_none());
    }
    reply.actions[0].session_id += 1;
    peer.write_all(&encode_frame(&reply).unwrap()).unwrap();
    peer.shutdown(Shutdown::Write).unwrap();
    assert!(matches!(
        event(&mut agent, &mut link, at(if manual { 5000 } else { ms })),
        PolicyEvent::Disconnected(_)
    ));
    let output = log.output();
    check_control(&output, manual, epoch, agent.timeline.control_epoch());
    assert_eq!(
        output.matches("Agent reply rejected").count(),
        usize::from(reason.is_some()) + 2 * usize::from(manual)
    );
    if let Some(reason) = reason {
        assert!(output.contains(&format!(
                "Agent reply rejected tick={} request_epoch={} current_epoch={epoch} reason=\"{reason}\" elapsed_us={}",
                step.tick_id, step.control_epoch, ms * 1000
            )), "{output}");
    }
}

fn check_control(output: &str, manual: bool, epoch: u64, after: u64) {
    assert_eq!(
        output.matches("Agent takeover").count(),
        usize::from(manual),
        "{output}"
    );
    assert_eq!(
        output.matches("Agent handback").count(),
        usize::from(manual),
        "{output}"
    );
    if manual {
        assert!(output.contains(&format!("Agent takeover epoch={epoch}")));
        assert!(output.contains(&format!("Agent handback epoch={after}")));
    }
}
