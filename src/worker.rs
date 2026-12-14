//! Named threads. Background jobs run at low CPU and idle I/O priority so they
//! never compete with decoding; short interactive jobs keep the default.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

/// A joinable background job.
pub fn spawn(
    name: &str,
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new().name(name.into()).spawn(move || {
        crate::source::background_io();
        work();
    })
}

/// A background job that reports through its own channel.
pub fn detached(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(error) = spawn(name, work) {
        log::error!("Starting {name}: {error}");
    }
}

/// A short job the user is waiting for, at normal priority.
pub fn foreground(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(error) = thread::Builder::new().name(name.into()).spawn(work) {
        log::error!("Starting {name}: {error}");
    }
}

/// Owned by whoever started the job; the job holds only the flag. Dropping
/// the owner requests cancellation.
#[derive(Default)]
pub struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
impl Drop for Cancellation {
    fn drop(&mut self) {
        self.cancel();
    }
}
