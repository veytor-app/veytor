//! Captures what the code under test logs, so that a test can wait on a line or read it.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::DefaultGuard;
use tracing::{Event, Level, Metadata, Subscriber};

/// Captures the logs of this thread until the guard drops. A test whose runtime has one thread
/// also sees those of the tasks it spawns.
pub fn capture() -> (DefaultGuard, mpsc::UnboundedReceiver<String>) {
    let (sent, lines) = mpsc::unbounded_channel();
    let guard = tracing::subscriber::set_default(Lines {
        sent,
        spans: AtomicU64::new(0),
    });
    (guard, lines)
}

/// Sends every span and event to the test as one line of its level, name and fields.
struct Lines {
    sent: mpsc::UnboundedSender<String>,
    spans: AtomicU64,
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        write!(self.0, " {}={value:?}", field.name()).expect("write to a string");
    }
}

impl Lines {
    fn send(&self, start: String, record: impl FnOnce(&mut Line)) {
        let mut line = Line(start);
        record(&mut line);
        let _ = self.sent.send(line.0);
    }
}

impl Subscriber for Lines {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::DEBUG
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let name = span.metadata().name();
        self.send(format!("SPAN {name}"), |line| span.record(line));
        Id::from_u64(self.spans.fetch_add(1, Ordering::Relaxed) + 1)
    }

    fn record(&self, _span: &Id, values: &Record<'_>) {
        self.send("RECORD".to_owned(), |line| values.record(line));
    }

    fn event(&self, event: &Event<'_>) {
        let level = event.metadata().level();
        self.send(level.to_string(), |line| event.record(line));
    }

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}
    fn enter(&self, _span: &Id) {}
    fn exit(&self, _span: &Id) {}
}
