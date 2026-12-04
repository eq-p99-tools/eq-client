//! A captured checklist export, serialized independently of subsequent row updates.
use serde_json::{Value, json};

use super::{
    super::{files, protocol},
    Run,
};
use crate::background::Background;

#[derive(Default)]
pub(in crate::script::control) struct Export {
    last: Option<Snapshot>,
    job: Background<Result<(), String>>,
}

struct Snapshot {
    target: files::RunbookExport,
    runbook_id: u64,
    revision: u64,
    marks: usize,
    result: Option<Result<(), String>>,
}

impl Export {
    pub(super) fn busy(&self) -> bool {
        self.job.pending(Some(0))
    }

    pub(in crate::script::control) fn queue(
        &mut self,
        writer: files::Writer,
        run: &Run,
        target: files::RunbookExport,
        instance: &str,
        admission_id: Option<u64>,
    ) -> Result<(), &'static str> {
        self.poll();
        if self.busy() {
            return Err("runbook_export_busy");
        }
        let bytes = serde_json::to_vec(&json!({
            "version":protocol::VERSION,"instance":instance,"request_id":target.request_id(),
            "admission_id":admission_id,"runbook":run.json(),
        }))
        .expect("bounded runbook export serializes");
        self.last = Some(Snapshot {
            target,
            runbook_id: run.id,
            revision: run.revision,
            marks: run.marks().len(),
            result: None,
        });
        self.job
            .start(0, move || writer.export_runbook(target, &bytes));
        Ok(())
    }

    pub(in crate::script::control) fn poll(&mut self) {
        if let Some(result) = self.job.poll(Some(0))
            && let Some(last) = &mut self.last
        {
            last.result = Some(result.map_err(|error| protocol::message(&error)));
        }
    }

    pub(in crate::script::control) fn json(&self, closed: bool) -> Option<Value> {
        let last = self.last.as_ref()?;
        let (state, error) = match &last.result {
            None if closed => ("unconfirmed", None),
            None => ("writing", None),
            Some(Ok(())) => ("written", None),
            Some(Err(error)) => ("failed", Some(error)),
        };
        Some(json!({
            "request_id":last.target.request_id(),"runbook_id":last.runbook_id,"revision":last.revision,
            "state":state,"path":last.target.path(),"error":error,
        }))
    }

    pub(super) fn label(&self, run: &Run) -> &'static str {
        let Some(last) = self.last.as_ref().filter(|last| last.runbook_id == run.id) else {
            return "";
        };
        match last.result {
            None => "Writing export…",
            Some(Ok(())) if last.revision == run.revision && last.marks == run.marks().len() => {
                "Saved runbook-ui-export.json"
            }
            Some(Ok(())) => "Export contains an earlier checklist revision",
            Some(Err(_)) => "Export failed",
        }
    }

    #[cfg(test)]
    pub(in crate::script::control) fn hold_completion(&mut self) {
        assert!(self.last.is_some());
        self.job.keep_pending(0);
    }
}
