//! Deferred local dispatch wording, matched to its report kind. This is not
//! server acceptance or a petition outcome. Admission reset clears all entries.
use super::{Asked, ReportLine};
use eq_client_core::reports::ReportKind;
use std::collections::VecDeque;

/// Local results are emitted in command order by the session worker. Record
/// silent commands too, so their result cannot consume a later audible line.
pub(crate) const fn kind(command: &eq_client_core::ClientCommand) -> Option<ReportKind> {
    use eq_client_core::reports::ReportCommand;
    let eq_client_core::ClientCommand::Report(stamped) = command else {
        return None;
    };
    Some(match &stamped.command {
        ReportCommand::Petition { .. } => ReportKind::Petition,
        ReportCommand::Bug { .. } => ReportKind::Bug,
        ReportCommand::Feedback { .. } => ReportKind::Feedback,
        ReportCommand::ViewPetition | ReportCommand::DeletePetition => ReportKind::PetitionQueue,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingEcho {
    report: ReportKind,
    pub(super) line: ReportLine,
}

impl PendingEcho {
    pub(super) fn new(asked: &Asked, line: ReportLine) -> Self {
        let report = match asked {
            Asked::Petition(_) | Asked::GuideHelp(_) => ReportKind::Petition,
            Asked::Bug(_) => ReportKind::Bug,
            Asked::Feedback(_) => ReportKind::Feedback,
            Asked::ViewPetition | Asked::DeletePetition => ReportKind::PetitionQueue,
        };
        Self { report, line }
    }

    pub(crate) fn bug() -> Self {
        Self {
            report: ReportKind::Bug,
            line: super::bug_sent(),
        }
    }
}

/// Retain this many local submissions per kind, including silent placeholders.
const KEPT: usize = 32;

#[derive(Clone, Debug)]
struct EchoQueue {
    report: ReportKind,
    lines: VecDeque<Option<ReportLine>>,
    /// Unattributed trailing submissions. None means the count overflowed:
    /// attribution then stays unknown until the normal admission reset.
    skipped: Option<usize>,
}

/// FIFO per kind, bounded in memory. While an unattributed tail remains, new
/// submissions join that tail; matching local results drain it without words.
/// Normal attribution resumes once it drains, without changing dispatch.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReportEchoes(Vec<EchoQueue>);

impl ReportEchoes {
    pub(crate) fn remember(&mut self, report: Option<ReportKind>, echo: Option<PendingEcho>) {
        let Some(report) = report else { return };
        debug_assert!(echo.as_ref().is_none_or(|echo| echo.report == report));
        let index = self.0.iter().position(|queue| queue.report == report);
        let index = index.unwrap_or_else(|| {
            self.0.push(EchoQueue {
                report,
                lines: VecDeque::new(),
                skipped: Some(0),
            });
            self.0.len() - 1
        });
        let queue = &mut self.0[index];
        if queue.lines.len() == KEPT || queue.skipped != Some(0) {
            queue.skipped = queue.skipped.and_then(|count| count.checked_add(1));
            return;
        }
        queue.lines.push_back(echo.map(|echo| echo.line));
    }

    pub(crate) fn take(&mut self, report: ReportKind) -> Option<ReportLine> {
        let queue = self.0.iter_mut().find(|queue| queue.report == report)?;
        if let Some(line) = queue.lines.pop_front() {
            return line;
        }
        if let Some(count) = &mut queue.skipped {
            *count = count.saturating_sub(1);
        }
        None
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0
            .iter()
            .flat_map(|queue| &queue.lines)
            .flatten()
            .count()
    }
}
