//! tracing setup shared by both binaries. stdout may carry the protocol, so
//! these never log there.

use tracing_subscriber::EnvFilter;

/// `RUST_LOG` if set and valid, else `default`.
pub fn env_filter(default: &str) -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default))
}

/// Logs to stderr. `default` is the level used when `RUST_LOG` is unset.
pub fn init_stderr(default: &str) {
    tracing_subscriber::fmt().with_env_filter(env_filter(default)).with_writer(std::io::stderr).init();
}
