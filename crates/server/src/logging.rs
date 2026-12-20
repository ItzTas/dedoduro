use tracing_subscriber::EnvFilter;

const DEFAULT_LOG_FILTER: &str = "info,sqlx=warn";

/// Builds the log filter from `RUST_LOG`, falling back to `info` with sqlx's per-query lines
/// held back to warnings.
pub fn log_filter(rust_log: Option<&str>) -> EnvFilter {
    let spec = rust_log
        .filter(|spec| !spec.trim().is_empty())
        .unwrap_or(DEFAULT_LOG_FILTER);
    EnvFilter::builder().parse_lossy(spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn logged(rust_log: Option<&str>) -> String {
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_env_filter(log_filter(rust_log))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "sqlx::query", "sql statement");
            tracing::warn!(target: "sqlx::pool", "pool warning");
            tracing::info!(target: "dedodurod::serve", "listening");
            tracing::debug!(target: "dedodurod::serve", "debug detail");
        });
        let bytes = buffer.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn default_filter_logs_info_and_only_sqlx_warnings() {
        for rust_log in [None, Some(""), Some("  ")] {
            let output = logged(rust_log);
            assert!(output.contains("listening"), "{rust_log:?}: {output}");
            assert!(output.contains("pool warning"), "{rust_log:?}: {output}");
            assert!(!output.contains("sql statement"), "{rust_log:?}: {output}");
            assert!(!output.contains("debug detail"), "{rust_log:?}: {output}");
        }
    }

    #[test]
    fn rust_log_replaces_the_default_filter() {
        let output = logged(Some("info,sqlx=info"));
        assert!(output.contains("sql statement"), "{output}");
        assert!(output.contains("listening"), "{output}");
        assert!(!output.contains("debug detail"), "{output}");
    }
}
