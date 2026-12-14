//! The application log: stderr plus `$XDG_STATE_HOME/rivplayer/rivplayer.log`.
//! A bounded queue keeps disk I/O off the audio and presentation threads.
use log::{LevelFilter, Log, Metadata, Record};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;

struct Logger {
    lines: mpsc::SyncSender<Option<String>>,
    dropped: AtomicUsize,
}
static LOGGER: OnceLock<Logger> = OnceLock::new();

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.target().starts_with("rivplayer") && m.level() <= log::max_level()
    }
    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let line = format!(
            "{} {:5} [{}] {}: {}",
            timestamp(),
            r.level(),
            std::thread::current().name().unwrap_or("unnamed"),
            r.target(),
            r.args()
        );
        // Never wait for the disk on a real-time thread.
        if self.lines.try_send(Some(line)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
    fn flush(&self) {}
}

/// Local time with milliseconds, e.g. `2026-12-14 20:24:31.492`.
fn timestamp() -> String {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: both calls only write to the provided, properly sized structs.
    let local = unsafe {
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut now);
        let mut local: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now.tv_sec, &mut local);
        local
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        local.tm_year + 1900,
        local.tm_mon + 1,
        local.tm_mday,
        local.tm_hour,
        local.tm_min,
        local.tm_sec,
        now.tv_nsec / 1_000_000
    )
}

pub fn path() -> Option<PathBuf> {
    Some(
        rivplayer::files::xdg_dir("XDG_STATE_HOME", ".local/state")?
            .join("rivplayer/rivplayer.log"),
    )
}

fn open() -> Option<fs::File> {
    let path = path()?;
    fs::create_dir_all(path.parent()?).ok()?;
    // Keep one previous file so the log cannot grow without bound.
    if path.metadata().is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = fs::rename(&path, path.with_extension("log.1"));
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .ok()
}

/// Flushes queued lines when the process leaves `main`.
pub struct Guard(Option<std::thread::JoinHandle<()>>);
impl Drop for Guard {
    fn drop(&mut self) {
        if let (Some(handle), Some(logger)) = (self.0.take(), LOGGER.get()) {
            let _ = logger.lines.send(None);
            let _ = handle.join();
        }
    }
}

/// `file` is off for one-shot command-line checks, which only report to stderr.
pub fn init(verbose: bool, file: bool) -> Guard {
    let level = if verbose {
        LevelFilter::Debug
    } else {
        std::env::var("RIVPLAYER_LOG")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(LevelFilter::Info)
    };
    let (lines, receive) = mpsc::sync_channel::<Option<String>>(256);
    let logger = LOGGER.get_or_init(|| Logger {
        lines,
        dropped: AtomicUsize::new(0),
    });
    let handle = rivplayer::worker::spawn("application-log", move || {
        let mut file = file.then(open).flatten();
        while let Ok(Some(line)) = receive.recv() {
            let dropped = logger.dropped.swap(0, Ordering::Relaxed);
            let mut write = |line: &str| {
                eprintln!("{line}");
                if let Some(file) = &mut file {
                    let _ = writeln!(file, "{line}");
                }
            };
            if dropped > 0 {
                write(&format!(
                    "… {dropped} log lines dropped while the disk was busy"
                ));
            }
            write(&line);
        }
    })
    .ok();
    if handle.is_some() && log::set_logger(logger).is_ok() {
        log::set_max_level(level);
        // A panic on any thread reaches the log before the default report.
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log::error!("Panic: {info}");
            report(info);
        }));
    }
    log::debug!("Starting RivPlayer {}", env!("CARGO_PKG_VERSION"));
    Guard(handle)
}
