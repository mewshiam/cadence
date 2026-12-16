//! Rolling log files per category, the console, and a ring buffer for the dashboard.
//!
//! Every event is sorted into one of the seven [`LogCategory`] values by its tracing
//! target and appended to `logs/cadence.<category>.<date>.log`. Lines are redacted
//! before they are written anywhere: passwords, tokens and signed URL parameters never
//! reach a file.

use std::collections::VecDeque;
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use cadence_core::{BootstrapConfig, Error, LogCategory, Result};
use chrono::Utc;
use serde::Serialize;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{filter, fmt, registry, EnvFilter, Layer};

/// Lines kept for the dashboard.
pub const RING_CAPACITY: usize = 2_000;

/// One line of the dashboard's log view.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LogEntry {
    pub at: String,
    pub level: String,
    pub category: String,
    pub target: String,
    pub message: String,
}

/// The latest log lines of every category, for the dashboard and the WebSocket.
#[derive(Default)]
pub struct LogBuffer {
    entries: Mutex<VecDeque<LogEntry>>,
}

impl LogBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&self, entry: LogEntry) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= RING_CAPACITY {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    /// The lines that pass every filter; newest last. `level` is the lowest level kept
    /// (`trace`, `debug`, `info`, `warn`, `error`), `query` a case-insensitive substring.
    pub fn entries(&self, category: &str, level: &str, query: &str, limit: usize) -> Vec<LogEntry> {
        let minimum = level_rank(level);
        let query = query.to_lowercase();
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .iter()
            .filter(|entry| category.is_empty() || entry.category == category)
            .filter(|entry| level_rank(&entry.level) >= minimum)
            .filter(|entry| query.is_empty() || entry.message.to_lowercase().contains(&query))
            .rev()
            .take(limit)
            .rev()
            .cloned()
            .collect()
    }

    pub fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn level_rank(level: &str) -> u8 {
    match level {
        "trace" => 1,
        "debug" => 2,
        "info" => 3,
        "warn" => 4,
        "error" => 5,
        _ => 0,
    }
}

/// Which log file an event belongs to, judged by its tracing target.
pub fn category_of(target: &str) -> LogCategory {
    const PREFIXES: [(&str, LogCategory); 13] = [
        ("cadence::ts3", LogCategory::TeamSpeak),
        ("cadence_ts3", LogCategory::TeamSpeak),
        ("tsclientlib", LogCategory::TeamSpeak),
        ("tsproto", LogCategory::TeamSpeak),
        ("cadence::provider", LogCategory::Provider),
        ("cadence_providers", LogCategory::Provider),
        ("cadence::proxy", LogCategory::Proxy),
        ("cadence_net", LogCategory::Proxy),
        ("cadence::audio", LogCategory::Audio),
        ("cadence::playback", LogCategory::Audio),
        ("cadence::cache", LogCategory::Audio),
        ("cadence::service", LogCategory::Service),
        ("cadence::security", LogCategory::Security),
    ];
    PREFIXES
        .iter()
        .find(|(prefix, _)| target.starts_with(prefix))
        .map(|(_, category)| *category)
        .unwrap_or(LogCategory::Application)
}

fn redaction() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)((?:password|passwd|token|api_?key|secret|signature|sig|credential|cookie|authorization)["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s&"']+)|([?&](?:access_token|token|sig|signature|key|apikey|api_key|password)=)([^&\s]+)"#,
        )
        .expect("static redaction pattern")
    })
}

/// Replace the values of credentials and signed URL parameters in `text`.
pub fn redact(text: &str) -> String {
    redaction()
        .replace_all(text, |caps: &regex::Captures| {
            match (caps.get(1), caps.get(2)) {
                (Some(key), _) => format!("{}<redacted>", key.as_str()),
                (_, Some(key)) => format!("{}<redacted>", key.as_str()),
                _ => String::new(),
            }
        })
        .into_owned()
}

/// A writer that redacts every completed line before passing it on.
struct Redacting<W: Write> {
    inner: W,
    line: String,
}

impl<W: Write> Write for Redacting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.line.push_str(&String::from_utf8_lossy(buf));
        let mut newline = self.line.find('\n');
        while let Some(at) = newline {
            let line: String = self.line.drain(..=at).collect();
            self.inner.write_all(redact(&line).as_bytes())?;
            newline = self.line.find('\n');
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.inner.write_all(redact(&line).as_bytes())?;
        }
        self.inner.flush()
    }
}

struct RedactingMaker<W: Write + Clone>(W);

impl<'a, W: Write + Clone + 'a> MakeWriter<'a> for RedactingMaker<W> {
    type Writer = Redacting<W>;

    fn make_writer(&'a self) -> Self::Writer {
        Redacting {
            inner: self.0.clone(),
            line: String::new(),
        }
    }
}

/// `RollingFileAppender` behind an `Arc`, so one appender can serve every event.
#[derive(Clone)]
struct SharedAppender(Arc<RollingFileAppender>);

impl Write for SharedAppender {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The tracing layer behind [`LogBuffer`].
struct RingLayer {
    buffer: Arc<LogBuffer>,
}

struct MessageVisitor(String);

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for RingLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut message = MessageVisitor(String::new());
        event.record(&mut message);
        let metadata = event.metadata();
        self.buffer.push(LogEntry {
            at: Utc::now().to_rfc3339(),
            level: metadata.level().as_str().to_ascii_lowercase(),
            category: category_of(metadata.target()).as_str().to_string(),
            target: metadata.target().to_string(),
            message: redact(&message.0),
        });
    }
}

/// File name prefix of every log file.
const FILE_PREFIX: &str = "cadence.";

fn prune_old_files(dir: &Path, max_files: usize) {
    if max_files == 0 {
        return;
    }
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut per_category: std::collections::BTreeMap<String, Vec<PathBuf>> =
        std::collections::BTreeMap::new();
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(file) = LogFile::from_name(&name) {
            per_category
                .entry(file.category)
                .or_default()
                .push(entry.path());
        }
    }
    for files in per_category.values_mut() {
        // The date in the name sorts chronologically.
        files.sort();
        let excess = files.len().saturating_sub(max_files);
        for stale in files.iter().take(excess) {
            let _ = fs::remove_file(stale);
        }
    }
}

/// A log file in the log directory.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LogFile {
    pub name: String,
    pub category: String,
    pub bytes: u64,
    pub modified: String,
}

impl LogFile {
    /// `cadence.<category>.<date>.log` files only; anything else is not served.
    fn from_name(name: &str) -> Option<Self> {
        let rest = name.strip_prefix(FILE_PREFIX)?;
        let (category, date) = rest.split_once('.')?;
        if !date.ends_with(".log") || LogCategory::ALL.iter().all(|c| c.as_str() != category) {
            return None;
        }
        Some(Self {
            name: name.to_string(),
            category: category.to_string(),
            bytes: 0,
            modified: String::new(),
        })
    }

    fn with_metadata(mut self, metadata: Metadata) -> Self {
        self.bytes = metadata.len();
        self.modified = metadata
            .modified()
            .ok()
            .and_then(|time| {
                time.duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|since| chrono::DateTime::from_timestamp(since.as_secs() as i64, 0))
            })
            .flatten()
            .map(|at| at.to_rfc3339())
            .unwrap_or_default();
        self
    }
}

/// The log files on disk, newest first.
pub fn list_files(dir: &Path) -> Vec<LogFile> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<LogFile> = read
        .flatten()
        .filter_map(|entry| {
            let file = LogFile::from_name(&entry.file_name().to_string_lossy())?;
            Some(file.with_metadata(entry.metadata().ok()?))
        })
        .collect();
    files.sort_by(|a, b| b.name.cmp(&a.name));
    files
}

/// The text of one log file; `None` for a name that is not a log file of this run.
pub fn read_file(dir: &Path, name: &str) -> Option<Vec<u8>> {
    LogFile::from_name(name)?;
    fs::read(dir.join(name)).ok()
}

/// Install the global subscriber: one rolling file per category, the console when
/// `bootstrap.logging.console` is set, and the ring buffer the dashboard reads.
pub fn init_logging(bootstrap: &BootstrapConfig, dir: &Path) -> Result<Arc<LogBuffer>> {
    std::fs::create_dir_all(dir).map_err(|e| Error::Io(e))?;
    prune_old_files(dir, bootstrap.logging.max_files);
    let level = if bootstrap.logging.level.trim().is_empty() {
        "info".to_string()
    } else {
        bootstrap.logging.level.trim().to_string()
    };
    let global = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(&level))
        .map_err(|e| Error::Config(format!("logging level `{level}`: {e}")))?;
    let buffer = Arc::new(LogBuffer::new());

}

/// One rolling file per category; its lines are redacted before they are written.
fn file_layer(
    dir: &Path,
    json: bool,
    max_files: usize,
    category: LogCategory,
) -> Result<impl Layer<registry::Registry>> {
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::daily())
        .filename_prefix(format!("{FILE_PREFIX}{}", category.as_str()))
        .filename_suffix("log")
        .max_log_files(max_files)
        .build(dir)
        .map_err(|e| Error::Config(format!("log files in {}: {e}", dir.display())))?;
    let writer = RedactingMaker(SharedAppender(Arc::new(appender)));
    let layer = fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(true);
    let layer = if json { layer.json().boxed() } else { layer.boxed() };
    Ok(layer.with_filter(filter::filter_fn(move |metadata| {
        category_of(metadata.target()) == category
    })))
}

fn init_logging_tail(dir: &Path, bootstrap: &BootstrapConfig, buffer: &Arc<LogBuffer>) -> Result<()> {
    let subscriber = registry().with(global).with(RingLayer {
        buffer: buffer.clone(),
    });
    let subscriber = subscriber.with(file_layer(dir, bootstrap.logging.json, bootstrap.logging.max_files, LogCategory::Application)?);
    let subscriber = subscriber.with(file_layer(dir, bootstrap.logging.json, bootstrap.logging.max_files, LogCategory::TeamSpeak)?);
    let subscriber = subscriber.with(file_layer(dir, bootstrap.logging.json, bootstrap.logging.max_files, LogCategory::Provider)?);
    let subscriber = subscriber.with(file_layer(dir, bootstrap.logging.json, bootstrap.logging.max_files, LogCategory::Proxy)?);
    let subscriber = subscriber.with(file_layer(dir, bootstrap.logging.json, bootstrap.logging.max_files, LogCategory::Audio)?);
    let subscriber = subscriber.with(file_layer(dir, bootstrap.logging.json, bootstrap.logging.max_files, LogCategory::Service)?);
    let subscriber = subscriber.with(file_layer(dir, bootstrap.logging.json, bootstrap.logging.max_files, LogCategory::Security)?);
    let subscriber = if bootstrap.logging.console {
        subscriber.with(
            fmt::layer()
                .with_writer(RedactingMaker(io::stderr()))
                .with_target(false),
        )
    } else {
        subscriber
    };
    subscriber
        .try_init()
        .map_err(|e| Error::Config(format!("logging: {e}")))?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_sorted_into_categories() {
        assert_eq!(
            category_of("cadence::playback::player"),
            LogCategory::Audio
        );
        assert_eq!(
            category_of("tsclientlib::connection"),
            LogCategory::TeamSpeak
        );
        assert_eq!(category_of("cadence::proxy::route"), LogCategory::Proxy);
        assert_eq!(category_of("cadence::security::auth"), LogCategory::Security);
        assert_eq!(category_of("reqwest::async_impl"), LogCategory::Application);
    }

    #[test]
    fn secrets_and_signed_parameters_are_redacted() {
        let line = "login password=hunter2 for user; token: \"abc def\"; \
https://host/a.mp4?sig=xyz&rate=1&x=2 Authorization: Bearer q";
        let redacted = redact(&line);
        assert!(!redacted.contains("hunter2"), "{redacted}");
        assert!(!redacted.contains("abc def"), "{redacted}");
        assert!(!redacted.contains("sig=xyz"), "{redacted}");
        assert!(redacted.contains("sig=<redacted>&rate=1&x=2"), "{redacted}");
        assert!(!redacted.contains("Bearer q"), "{redacted}");
    }

    #[test]
    fn only_log_files_of_this_app_are_served() {
        let file = LogFile::from_name("cadence.audio.2026-12-16.log").expect("a log file");
        assert_eq!(file.category, "audio");
        assert!(LogFile::from_name("cadence.db").is_none());
        assert!(LogFile::from_name("cadence.other.2026-12-16.log").is_none());
        assert!(LogFile::from_name("../../etc/passwd").is_none());
    }

    #[test]
    fn the_ring_keeps_the_newest_lines_and_filters() {
        let buffer = LogBuffer::new();
        for index in 0..(RING_CAPACITY + 10) {
            buffer.push(LogEntry {
                at: String::new(),
                level: if index % 2 == 0 { "info" } else { "warn" }.into(),
                category: "audio".into(),
                target: String::new(),
                message: format!("line {index}"),
            });
        }
        assert_eq!(buffer.len(), RING_CAPACITY);
        let all = buffer.entries("", "trace", "", 10);
        assert_eq!(all.len(), 10);
        assert_eq!(all[0].message, "line 10");
        let warnings = buffer.entries("audio", "warn", "line 1999", 10);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].message, "line 1999");
        assert!(buffer.entries("teamspeak", "trace", "", 10).is_empty());
    }

    #[test]
    fn the_redacting_writer_redacts_complete_lines() {
        let mut sink = Vec::new();
        {
            let mut writer = Redacting {
                inner: &mut sink,
                line: String::new(),
            };
            writer.write_all(b"password=abc ").unwrap();
            writer.write_all(b"def\nnext\n").unwrap();
        }
        let text = String::from_utf8(sink).unwrap();
        assert_eq!(text, "password=<redacted> def\nnext\n");
    }
}
