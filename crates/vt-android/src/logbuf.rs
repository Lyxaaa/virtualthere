//! Logging: `tracing` events go to Android logcat and into a ring buffer that `statusJson`
//! exposes, so the app can show recent server logs without root or `adb logcat`.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Mutex, Once};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

const CAPACITY: usize = 300;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LogLine {
    /// Milliseconds since the Unix epoch.
    pub t: u64,
    pub level: &'static str,
    pub msg: String,
}

static RING: Mutex<VecDeque<LogLine>> = Mutex::new(VecDeque::new());
static INIT: Once = Once::new();

pub fn push(level: &'static str, msg: String) {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    if ring.len() == CAPACITY {
        ring.pop_front();
    }
    ring.push_back(LogLine { t, level, msg });
}

/// The most recent `n` lines, oldest first.
pub fn recent(n: usize) -> Vec<LogLine> {
    let ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    let skip = ring.len().saturating_sub(n);
    ring.iter().skip(skip).cloned().collect()
}

#[derive(Default)]
struct Visitor {
    message: String,
    fields: String,
}

impl Visit for Visitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }
}

struct RingLayer;

fn level_name(l: &Level) -> &'static str {
    match *l {
        Level::ERROR => "ERROR",
        Level::WARN => "WARN",
        Level::INFO => "INFO",
        Level::DEBUG => "DEBUG",
        Level::TRACE => "TRACE",
    }
}

impl<S: Subscriber> Layer<S> for RingLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut v = Visitor::default();
        event.record(&mut v);
        let meta = event.metadata();
        let target = meta.target().rsplit("::").next().unwrap_or("");
        let msg = format!("{target}: {}{}", v.message, v.fields);
        android::write(meta.level(), &msg);
        push(level_name(meta.level()), msg);
    }
}

#[cfg(target_os = "android")]
mod android {
    use std::ffi::{CString, c_char, c_int};

    use tracing::Level;

    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }

    pub fn write(level: &Level, msg: &str) {
        let prio = match *level {
            Level::ERROR => 6,
            Level::WARN => 5,
            Level::INFO => 4,
            Level::DEBUG => 3,
            Level::TRACE => 2,
        };
        let text = CString::new(msg.replace('\0', " ")).unwrap_or_default();
        // SAFETY: both strings are valid NUL-terminated C strings.
        unsafe { __android_log_write(prio, c"VirtualThere".as_ptr(), text.as_ptr()) };
    }
}

#[cfg(not(target_os = "android"))]
mod android {
    pub fn write(_level: &tracing::Level, _msg: &str) {}
}

/// Install the global subscriber and a panic hook (idempotent).
pub fn init() {
    INIT.call_once(|| {
        let filter = Targets::new()
            .with_default(Level::INFO)
            .with_target("vt_backend_usbfs", Level::DEBUG);
        let _ = tracing_subscriber::registry()
            .with(RingLayer.with_filter(filter))
            .try_init();
        std::panic::set_hook(Box::new(|info| {
            tracing::error!("panic: {info}");
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_land_in_the_ring_buffer_with_level_and_fields() {
        init();
        tracing::info!(port = 3240, "listening");
        tracing::debug!(target: "vt_backend_usbfs::device", "claimed interface 0");
        tracing::trace!("too verbose");
        let lines = recent(50);
        assert!(lines.iter().any(|l| l.level == "INFO"
            && l.msg.contains("listening")
            && l.msg.contains("port=3240")));
        assert!(
            lines
                .iter()
                .any(|l| l.level == "DEBUG" && l.msg.contains("claimed interface 0"))
        );
        assert!(!lines.iter().any(|l| l.msg.contains("too verbose")));
    }

    #[test]
    fn ring_is_bounded() {
        for i in 0..(CAPACITY + 50) {
            push("INFO", format!("line {i}"));
        }
        let all = recent(10_000);
        assert!(all.len() <= CAPACITY);
        assert_eq!(all.last().unwrap().msg, format!("line {}", CAPACITY + 49));
        assert_eq!(recent(3).len(), 3);
    }
}
