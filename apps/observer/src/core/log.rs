//! Minimal `tracing::Subscriber` for the observer (no `tracing-subscriber` dependency).

use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::metadata::LevelFilter;
use tracing::{span, Event, Level, Metadata, Subscriber};

use crate::outbox::time::now_rfc3339_utc;

/// Parsed `RUST_LOG` filter, like `tracing-subscriber`'s `EnvFilter` for the simple cases:
/// comma-separated `level` or `target=level` directives. An event takes the level of the
/// longest directive target its target starts with, else the bare level; unset means `info`
/// for everything. With only targeted directives, other targets are off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFilter {
    targets: Vec<(String, LevelFilter)>,
    default: LevelFilter,
}

impl LogFilter {
    pub fn from_env() -> Self {
        let raw = std::env::var("RUST_LOG").ok();
        Self::parse(raw.as_deref())
    }

    pub fn parse(raw: Option<&str>) -> Self {
        let mut targets: Vec<(String, LevelFilter)> = Vec::new();
        let mut bare: Option<LevelFilter> = None;
        for part in raw.unwrap_or("").split(',') {
            let directive = part.trim();
            if directive.is_empty() {
                continue;
            }
            match directive.split_once('=') {
                Some((target, lvl)) => {
                    if let (false, Some(lvl)) = (target.trim().is_empty(), parse_level(lvl.trim())) {
                        targets.retain(|(t, _)| t != target.trim());
                        targets.push((target.trim().to_string(), lvl));
                    }
                }
                None => {
                    if let Some(lvl) = parse_level(directive) {
                        bare = Some(lvl);
                    }
                }
            }
        }
        let default = match (bare, targets.is_empty()) {
            (Some(b), _) => b,
            (None, true) => LevelFilter::INFO,
            (None, false) => LevelFilter::OFF,
        };
        Self { targets, default }
    }

    fn level_for(&self, target: &str) -> LevelFilter {
        self.targets
            .iter()
            .filter(|(t, _)| target.starts_with(t.as_str()))
            .max_by_key(|(t, _)| t.len())
            .map(|(_, l)| *l)
            .unwrap_or(self.default)
    }

    pub fn allows(&self, target: &str, level: Level) -> bool {
        level <= self.level_for(target)
    }

    pub fn max_level(&self) -> LevelFilter {
        self.targets.iter().map(|(_, l)| *l).fold(self.default, LevelFilter::max)
    }
}

fn parse_level(raw: &str) -> Option<LevelFilter> {
    match raw.to_ascii_lowercase().as_str() {
        "off" => Some(LevelFilter::OFF),
        "error" => Some(LevelFilter::ERROR),
        "warn" => Some(LevelFilter::WARN),
        "info" => Some(LevelFilter::INFO),
        "debug" => Some(LevelFilter::DEBUG),
        "trace" => Some(LevelFilter::TRACE),
        _ => None,
    }
}

enum LogSink {
    Stderr,
    File(Mutex<File>),
}

impl LogSink {
    fn write_line(&self, line: &str) {
        match self {
            LogSink::Stderr => {
                let mut err = std::io::stderr().lock();
                let _ = err.write_all(line.as_bytes());
            }
            LogSink::File(file) => {
                if let Ok(mut f) = file.lock() {
                    let _ = f.write_all(line.as_bytes());
                }
            }
        }
    }
}

static NEXT_SPAN: AtomicU64 = AtomicU64::new(1);

struct ObserverSubscriber {
    filter: LogFilter,
    sink: Arc<LogSink>,
}

/// Forwards records from crates that log through `log` (rustls, for one) to the same sink.
struct LogBridge {
    filter: LogFilter,
    sink: Arc<LogSink>,
}

fn tracing_level(level: log::Level) -> Level {
    match level {
        log::Level::Error => Level::ERROR,
        log::Level::Warn => Level::WARN,
        log::Level::Info => Level::INFO,
        log::Level::Debug => Level::DEBUG,
        log::Level::Trace => Level::TRACE,
    }
}

impl log::Log for LogBridge {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        self.filter.allows(metadata.target(), tracing_level(metadata.level()))
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = tracing_level(record.level());
        let mut line = format!("{} {:>5} {}: ", now_rfc3339_utc(), level, record.target());
        push_single_line(&mut line, &record.args().to_string());
        line.push('\n');
        self.sink.write_line(&line);
    }

    fn flush(&self) {}
}

fn install(sink: LogSink) {
    let filter = LogFilter::from_env();
    let sink = Arc::new(sink);
    let max = match filter.max_level() {
        LevelFilter::OFF => log::LevelFilter::Off,
        LevelFilter::ERROR => log::LevelFilter::Error,
        LevelFilter::WARN => log::LevelFilter::Warn,
        LevelFilter::INFO => log::LevelFilter::Info,
        LevelFilter::DEBUG => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    let bridge = LogBridge { filter: filter.clone(), sink: Arc::clone(&sink) };
    if log::set_logger(Box::leak(Box::new(bridge))).is_ok() {
        log::set_max_level(max);
    }
    let _ = tracing::subscriber::set_global_default(ObserverSubscriber { filter, sink });
}

impl Subscriber for ObserverSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.filter.allows(metadata.target(), *metadata.level())
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.filter.max_level())
    }

    fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
        // Spans are not recorded, but each needs its own non-zero id.
        span::Id::from_u64(NEXT_SPAN.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

    fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let line = format_event(&now_rfc3339_utc(), event);
        self.sink.write_line(&line);
    }

    fn enter(&self, _span: &span::Id) {}

    fn exit(&self, _span: &span::Id) {}
}

struct EventVisitor {
    message: Option<String>,
    fields: String,
}

impl EventVisitor {
    fn new() -> Self {
        Self {
            message: None,
            fields: String::new(),
        }
    }

    fn push_field_sep(&mut self) {
        if !self.fields.is_empty() {
            self.fields.push(' ');
        }
    }
}

impl Visit for EventVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.push_field_sep();
            let _ = write!(self.fields, "{}={value}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.push_field_sep();
            let _ = write!(self.fields, "{}={value:?}", field.name());
        }
    }
}

pub(crate) fn format_event(timestamp: &str, event: &Event<'_>) -> String {
    let mut visitor = EventVisitor::new();
    event.record(&mut visitor);

    let meta = event.metadata();
    let mut line = format!("{timestamp} {:>5} {}:", meta.level(), meta.target());
    if let Some(msg) = visitor.message {
        if !msg.is_empty() {
            line.push(' ');
            push_single_line(&mut line, &msg);
        }
    }
    if !visitor.fields.is_empty() {
        line.push(' ');
        push_single_line(&mut line, &visitor.fields);
    }
    line.push('\n');
    line
}

fn push_single_line(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '\r' | '\n' => out.push(' '),
            _ => out.push(c),
        }
    }
}

/// Install the observer logger writing plain lines to stderr (never stdout).
pub fn init_stderr() {
    install(LogSink::Stderr);
}

/// Install the observer logger appending plain lines (no ANSI) to `file`.
pub fn init_file(file: File) {
    install(LogSink::File(Mutex::new(file)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::sync::{Arc, Mutex};

    struct CaptureSubscriber {
        filter: LogFilter,
        timestamp: &'static str,
        lines: Arc<Mutex<Vec<String>>>,
    }

    impl Subscriber for CaptureSubscriber {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            self.filter.allows(metadata.target(), *metadata.level())
        }

        fn max_level_hint(&self) -> Option<LevelFilter> {
            Some(self.filter.max_level())
        }

        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(NEXT_SPAN.fetch_add(1, Ordering::Relaxed))
        }

        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}
        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}
        fn enter(&self, _span: &span::Id) {}
        fn exit(&self, _span: &span::Id) {}

        fn event(&self, event: &Event<'_>) {
            if !self.enabled(event.metadata()) {
                return;
            }
            let line = format_event(self.timestamp, event);
            self.lines.lock().unwrap().push(line);
        }
    }

    #[test]
    fn parse_rust_log_defaults_and_plain_levels() {
        let def = LogFilter::parse(None);
        assert!(def.allows("aoc_observer::core", Level::INFO));
        assert!(!def.allows("aoc_observer::core", Level::DEBUG));
        // Like the old EnvFilter default: dependencies' warnings still show.
        assert!(def.allows("hyper_util::client", Level::WARN));
        assert_eq!(def.max_level(), LevelFilter::INFO);
        assert_eq!(LogFilter::parse(Some("")), def);
        assert_eq!(LogFilter::parse(Some("not_a_level")), def);

        let warn = LogFilter::parse(Some("WARN"));
        assert!(warn.allows("aoc_observer", Level::WARN));
        assert!(!warn.allows("aoc_observer", Level::INFO));
        assert!(warn.allows("reqwest", Level::ERROR));
    }

    #[test]
    fn parse_rust_log_targeted_directives() {
        // The longest matching target wins, so a specific override beats the bare level.
        let f = LogFilter::parse(Some("info,aoc_observer::core::daemon=off"));
        assert!(!f.allows("aoc_observer::core::daemon", Level::ERROR));
        assert!(f.allows("aoc_observer::core::quota", Level::INFO));

        let f = LogFilter::parse(Some("warn,aoc_observer=debug,hyper_util=error"));
        assert!(f.allows("aoc_observer::core", Level::DEBUG));
        assert!(!f.allows("hyper_util::client", Level::WARN));
        assert!(f.allows("hyper_util::client", Level::ERROR));
        assert!(f.allows("rustls::conn", Level::WARN));
        assert!(!f.allows("rustls::conn", Level::INFO));
        assert_eq!(f.max_level(), LevelFilter::DEBUG);

        // Only targeted directives: everything else is off.
        let f = LogFilter::parse(Some("aoc_observer=debug"));
        assert!(f.allows("aoc_observer", Level::DEBUG));
        assert!(!f.allows("hyper", Level::ERROR));
    }

    #[test]
    fn formats_events_and_filters_targets() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sub = CaptureSubscriber {
            filter: LogFilter::parse(Some("aoc_observer=debug,hyper=off")),
            timestamp: "2026-12-07T19:05:47.123Z",
            lines: Arc::clone(&lines),
        };

        tracing::subscriber::with_default(sub, || {
            let _span = tracing::info_span!("ignored_span", id = 1).entered();
            tracing::info!("observer started");
            tracing::warn!(
                server_url = %"http://100.1.2.3:3001",
                retries = 3u32,
                "snapshot failed"
            );
            tracing::debug!(target: "aoc_observer::core", session_id = "s1", detail = "a\nb");
            tracing::error!(target: "hyper::client", "should be filtered out");
            tracing::trace!("below debug threshold");
        });

        let out = lines.lock().unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(
            out[0],
            "2026-12-07T19:05:47.123Z  INFO aoc_observer::core::log::tests: observer started\n"
        );
        assert_eq!(
            out[1],
            "2026-12-07T19:05:47.123Z  WARN aoc_observer::core::log::tests: snapshot failed server_url=http://100.1.2.3:3001 retries=3\n"
        );
        assert_eq!(
            out[2],
            "2026-12-07T19:05:47.123Z DEBUG aoc_observer::core: session_id=s1 detail=a b\n"
        );
    }

    #[test]
    fn file_sink_appends_rfc3339_lines() {
        let path = std::env::temp_dir().join(format!(
            "aoc-observer-log-test-{}.log",
            crate::outbox::time::new_uuid_v4()
        ));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        let sub = ObserverSubscriber {
            filter: LogFilter::parse(Some("info")),
            sink: Arc::new(LogSink::File(Mutex::new(file))),
        };

        tracing::subscriber::with_default(sub, || {
            tracing::info!(port = 3001u16, "listening");
        });

        let content = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(content.ends_with("  INFO aoc_observer::core::log::tests: listening port=3001\n"));
        // Leading timestamp is fixed-width RFC 3339 UTC.
        assert!(content.get(23..24) == Some("Z"));
    }
}
