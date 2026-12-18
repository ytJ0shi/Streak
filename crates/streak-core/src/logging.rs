//! Log file setup shared by both executables: `%LOCALAPPDATA%\Streak\logs\<name>.log.<date>`, 5 daily files.

use anyhow::{Context, Result};
use std::path::PathBuf;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Directory holding the log files.
pub fn log_dir() -> Result<PathBuf> {
    Ok(std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .context("LOCALAPPDATA is not set")?
        .join("Streak")
        .join("logs"))
}

/// Installs the global subscriber (file, plus stderr if `console`) and a panic hook that logs the
/// panic with a backtrace. Keep the returned guard alive for the lifetime of the process.
pub fn init(name: &str, console: bool) -> Result<WorkerGuard> {
    let dir = log_dir()?;
    std::fs::create_dir_all(&dir)?;
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(name)
        .filename_suffix("log")
        .max_log_files(5)
        .build(&dir)
        .context("opening log file")?;
    let (file, guard) = tracing_appender::non_blocking(appender);
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(console.then(tracing_subscriber::fmt::layer))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(file),
        )
        .init();
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current();
        tracing::error!(
            "panic in thread {:?}: {info}\n{bt}",
            thread.name().unwrap_or("<unnamed>")
        );
        prev(info);
    }));
    Ok(guard)
}
