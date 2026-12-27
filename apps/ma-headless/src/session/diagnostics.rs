//! Fixed labels only. SDK errors, diagnostics and status fields can carry
//! endpoint or character details even when they contain no credentials.
use crate::Outcome;
use eq_network::{
    client::{ClientEvent, ConnectionStage, RunError},
    transport::SessionTermination,
};

pub(super) const CLOSED: &str = "worker closed without logout evidence";
const DISCONNECTED: &str = "game session ended before logout reply";
const UNCONFIRMED: &str = "unconfirmed session exit";

#[derive(Default)]
pub(super) struct Progress(Option<ConnectionStage>);

impl Progress {
    pub(super) fn observe(&mut self, event: &ClientEvent) {
        if let ClientEvent::Progress(stage) = event {
            self.0 = Some(*stage);
        }
    }

    pub(super) fn stopped(&self, host: Outcome) -> Option<(&'static str, &'static str)> {
        match host {
            Err(why @ (CLOSED | DISCONNECTED | UNCONFIRMED | "world entry timed out")) => {
                Some((self.stage(), why))
            }
            _ => None,
        }
    }

    fn stage(&self) -> &'static str {
        use ConnectionStage as Stage;
        match self.0 {
            None => "startup",
            Some(Stage::ConnectingLogin) => "login connection",
            Some(Stage::Authenticating) => "authentication",
            Some(Stage::SelectingServer) => "server selection",
            Some(Stage::ConnectingWorld) => "world connection",
            Some(Stage::SelectingCharacter) => "character selection",
            Some(Stage::ConnectingZone) => "zone connection",
            Some(Stage::LoadingCharacter) => "character loading",
            Some(Stage::EnteringWorld) => "world entry",
            Some(Stage::Ready) => "in-world session",
            Some(Stage::Recording) => "record-only session",
            Some(_) => "unknown stage",
        }
    }

    // The SDK delivers Disconnected before returning its error. Report it
    // from the worker even if the host already acted on that event.
    pub(super) fn finish(
        &self,
        result: &Result<(), RunError>,
        cancelled: bool,
        report: impl FnOnce(&'static str, &'static str),
    ) -> Outcome {
        let reason = match result {
            Ok(()) => return Ok(()),
            Err(RunError::Handler(_)) if cancelled => return Ok(()),
            Err(RunError::Handler(_)) => "session event delivery failed",
            Err(RunError::Login(_)) => "login rejected",
            Err(RunError::PlayerAdmission(_)) => "character data could not be read",
            Err(RunError::Terminated(SessionTermination::PeerDisconnected { .. })) => {
                "peer disconnected"
            }
            Err(RunError::Terminated(SessionTermination::OutOfSession)) => {
                "peer no longer recognizes the session"
            }
            Err(RunError::Terminated(_)) => "transport session ended",
            // A configured-world refusal, protocol error and timeout can all
            // use this category. No one cause can be inferred from it.
            Err(RunError::Failed(_)) => "connection or protocol failure",
            Err(_) => "session failed",
        };
        report(self.stage(), reason);
        Err(reason)
    }
}

// The SDK's terminal result can explain a generic end of stream. It never
// replaces the host's more specific failure or confirmed logout.
pub(super) fn outcome(host: Outcome, worker: Outcome) -> Outcome {
    match host {
        Err(CLOSED | DISCONNECTED | UNCONFIRMED) => worker.and(host),
        _ => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_network::client::{ConnectionState, LoginError, PlayerAdmissionError, SessionStatus};

    #[test]
    fn timeout_and_disconnect_name_the_last_milestone_even_without_a_worker_error() {
        let mut progress = Progress::default();
        let timeout = "world entry timed out";
        assert_eq!(progress.stopped(Err(timeout)), Some(("startup", timeout)));
        progress.observe(&ClientEvent::Progress(ConnectionStage::ConnectingZone));
        progress.observe(&ClientEvent::Progress(ConnectionStage::LoadingCharacter));
        for why in [timeout, CLOSED, DISCONNECTED, UNCONFIRMED] {
            assert_eq!(progress.stopped(Err(why)), Some(("character loading", why)));
        }
        assert_eq!(progress.stopped(Err("camp reply timed out")), None);
        assert_eq!(progress.stopped(Ok(())), None);
    }

    #[test]
    fn disconnected_before_return_does_not_hide_the_stage_or_worker_failure() {
        let mut progress = Progress::default();
        progress.observe(&ClientEvent::Progress(ConnectionStage::ConnectingLogin));
        progress.observe(&ClientEvent::Progress(ConnectionStage::SelectingServer));
        progress.observe(&ClientEvent::Diagnostic("private diagnostic".into()));
        progress.observe(&ClientEvent::Status(SessionStatus::new(
            ConnectionState::Disconnected,
            "private session",
        )));
        let mut notice = None;
        let worker = progress.finish(
            &Err(RunError::Failed(anyhow::anyhow!("private error"))),
            true,
            |stage, reason| notice = Some((stage, reason)),
        );
        assert_eq!(
            notice,
            Some(("server selection", "connection or protocol failure"))
        );
        assert_eq!(worker, Err("connection or protocol failure"));
        assert_eq!(
            outcome(Err("game session ended before logout reply"), worker),
            worker
        );
        assert_eq!(outcome(Err(CLOSED), worker), worker);
        assert_eq!(outcome(Err(CLOSED), Ok(())), Err(CLOSED));
        assert_eq!(outcome(Ok(()), worker), Ok(()));
        for why in [
            "camp unconfirmed",
            "world entry timed out",
            "session event backlog",
        ] {
            assert_eq!(outcome(Err(why), worker), Err(why));
        }
    }

    #[test]
    fn only_typed_failures_name_a_specific_reason() {
        let mut progress = Progress::default();
        assert_eq!(progress.stage(), "startup");
        progress.observe(&ClientEvent::Progress(ConnectionStage::Authenticating));
        for (error, why) in [
            (
                RunError::Login(LoginError::InvalidCredentials),
                "login rejected",
            ),
            (
                RunError::PlayerAdmission(PlayerAdmissionError),
                "character data could not be read",
            ),
            (
                RunError::Terminated(SessionTermination::PeerDisconnected { reason: Some(19) }),
                "peer disconnected",
            ),
            (
                RunError::Terminated(SessionTermination::OutOfSession),
                "peer no longer recognizes the session",
            ),
            (
                RunError::Handler(anyhow::anyhow!("private handler")),
                "session event delivery failed",
            ),
        ] {
            let mut notice = None;
            assert_eq!(
                progress.finish(&Err(error), false, |s, r| notice = Some((s, r))),
                Err(why)
            );
            assert_eq!(notice, Some(("authentication", why)));
        }
        let stopped = RunError::Handler(anyhow::anyhow!("host stopped"));
        for result in [Ok(()), Err(stopped)] {
            assert_eq!(
                progress.finish(&result, true, |_, _| panic!("unexpected failure")),
                Ok(())
            );
        }
    }
}
