//! A report for each panic: where, the thread, the backtrace and, when it is
//! fixed text, the message. A panic at a place that already reported this run
//! writes no second one, so a panic caught and repeated can't fill the disk.
use std::{
    backtrace::Backtrace,
    collections::HashSet,
    panic::PanicHookInfo,
    sync::{Mutex, TryLockError},
};

use crate::report::{self, Kind, Log, Report};

static REPORTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Install the client's panic hook. Only a collision search with its own
/// recovery on this thread bypasses the normal log, report and console.
pub fn install_panic_hook(catching_search: fn() -> bool) {
    let warned = Mutex::new(HashSet::new());
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        if catching_search() {
            let place = location(panic);
            // Keep these places separate from actual crashes, even if the
            // same library code later panics outside a guarded search.
            let first = warned
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(place.clone());
            if first {
                tracing::warn!(
                    target: "eq_client",
                    at = short_place(&place),
                    "A collision check failed. The client continued."
                );
            }
            return;
        }
        tracing::error!(target: "eq_client", "The client panicked: {panic}");
        report_panic(panic);
        report(panic);
    }));
}

fn location(panic: &PanicHookInfo<'_>) -> String {
    panic.location().map_or_else(
        || "an unknown place".to_owned(),
        |location| {
            format!(
                "{}:{}:{}",
                report::source_place(location.file()),
                location.line(),
                location.column()
            )
        },
    )
}

/// Writes a report of `panic`, for the client's panic hook. Logs where the
/// report went. Does nothing before [`crate::configure`].
pub fn report_panic(panic: &PanicHookInfo<'_>) {
    if crate::reports().is_none() {
        return;
    }
    let place = location(panic);
    // A panic while the set is held (a panic in here) only skips the check.
    let first = match REPORTED.try_lock() {
        Ok(mut reported) => reported.get_or_insert_default().insert(place.clone()),
        Err(TryLockError::Poisoned(poisoned)) => poisoned
            .into_inner()
            .get_or_insert_default()
            .insert(place.clone()),
        Err(TryLockError::WouldBlock) => true,
    };
    if !first {
        return;
    }
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("unnamed").to_owned();
    let backtrace = report::backtrace_places(&Backtrace::force_capture().to_string());
    let mut sections = vec![("Backtrace", backtrace)];
    let mut local = Vec::new();
    let title = match message(panic) {
        Message::Fixed(text) => {
            sections.insert(0, ("Message", text.to_owned()));
            let first_line = text.lines().next().unwrap_or_default();
            format!("Client panic: {first_line} ({})", short_place(&place))
        }
        Message::Formatted(text) => {
            local.push(("The panic's message", text));
            format!("Client panic at {}", short_place(&place))
        }
    };
    let Some(folder) = report::write(Report {
        kind: Kind::Panic,
        title,
        facts: vec![("Where", place), ("Thread", thread)],
        sections,
        local,
        log: Log::Recent,
        dump: true,
    }) else {
        return;
    };
    tracing::error!(report = %folder.display(), "Wrote a crash report");
    // Whatever the log does, the console says where the report is.
    eprintln!("Wrote a crash report to {}", folder.display());
}

/// What a panic said.
enum Message {
    /// Text built into the client.
    Fixed(&'static str),
    /// Text made as the client ran, which can quote anything.
    Formatted(String),
}

/// A panic carries a `&'static str` when its message had nothing to fill in,
/// and a `String` otherwise.
fn message(panic: &PanicHookInfo<'_>) -> Message {
    let payload = panic.payload();
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        Message::Fixed(text)
    } else if let Some(text) = payload.downcast_ref::<String>() {
        Message::Formatted(text.clone())
    } else {
        Message::Fixed("(a panic without a message)")
    }
}

/// The file's name and line, without its folders.
fn short_place(place: &str) -> &str {
    place.rsplit(['/', '\\']).next().unwrap_or(place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_shown_by_its_file() {
        assert_eq!(
            short_place("crates/eq-client-render/src/lib.rs:12:5"),
            "lib.rs:12:5"
        );
        assert_eq!(short_place("crates\\core\\src\\a.rs:1:1"), "a.rs:1:1");
        assert_eq!(short_place("an unknown place"), "an unknown place");
    }
}
