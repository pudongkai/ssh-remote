//! Passes the library's log to the app, whose system log it belongs in.

use std::io::{self, Write};
use std::sync::Arc;

use tracing_subscriber::EnvFilter;

/// What is logged. Requests carry no terminal input, and neither passwords
/// nor keys appear.
const FILTER: &str = "off,sshr_mobile_core=info,sshr_proto=info";

/// Receives the log, one line per call, on any thread. Must return quickly,
/// without waiting for another thread, and must not throw or call the library.
#[uniffi::export(with_foreign)]
pub trait LogSink: Send + Sync {
    fn log(&self, line: String);
}

/// Starts passing the log on. Later calls have no effect.
#[uniffi::export]
pub fn init_logging(sink: Arc<dyn LogSink>) {
    // The system log adds the time itself.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(FILTER))
        .with_ansi(false)
        .without_time()
        .with_writer(move || Line { sink: sink.clone(), text: Vec::new() })
        .try_init();
}

/// Collects one event, which is passed on when the writer is dropped.
struct Line {
    sink: Arc<dyn LogSink>,
    text: Vec<u8>,
}

impl Write for Line {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.text.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.text);
        if !text.trim_end().is_empty() {
            self.sink.log(text.trim_end().to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct Lines(Mutex<Vec<String>>);

    impl LogSink for Lines {
        fn log(&self, line: String) {
            self.0.lock().unwrap().push(line);
        }
    }

    #[test]
    fn each_event_is_one_line_for_the_app() {
        let lines = Arc::new(Lines::default());
        init_logging(lines.clone());
        tracing::info!(id = 3, "opened");
        tracing::debug!("detail");
        let lines = lines.0.lock().unwrap();
        let ours: Vec<&String> = lines.iter().filter(|l| l.contains("logging::tests")).collect();
        assert_eq!(ours.len(), 1, "{lines:?}");
        assert!(ours[0].contains("opened") && ours[0].contains("id=3"), "{ours:?}");
    }
}
