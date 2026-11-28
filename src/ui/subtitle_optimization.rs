use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use eframe::egui;
use rivplayer::engine::{Cue, OptimizedCaptions};

use super::preferences::OriginalSubtitles;

pub enum State {
    Running(Job),
    Loading(PathBuf),
    Finished {
        label: &'static str,
        percent: Option<u8>,
        until: Instant,
    },
}

impl State {
    pub fn in_progress(&self) -> bool {
        matches!(self, Self::Running(_) | Self::Loading(_))
    }

    pub fn finished(ctx: &egui::Context, label: &'static str, percent: Option<u8>) -> Self {
        let duration = if percent.is_some() {
            Duration::from_millis(950)
        } else {
            Duration::from_secs(3)
        };
        ctx.request_repaint_after(duration);
        Self::Finished {
            label,
            percent,
            until: Instant::now() + duration,
        }
    }

    pub fn overlay(&self) -> (String, Option<u8>) {
        match self {
            Self::Running(job) => (
                format!("Optimizing subtitles · {}%", job.percent),
                Some(job.percent),
            ),
            Self::Loading(_) => ("Optimizing subtitles · 95%".into(), Some(95)),
            Self::Finished { label, percent, .. } => ((*label).into(), *percent),
        }
    }
}

enum Update {
    Progress(u8),
    Finished(Result<Option<PathBuf>>),
}

pub struct Job {
    pub original: OriginalSubtitles,
    updates: Receiver<Update>,
    percent: u8,
}

impl Job {
    pub fn start(
        video: PathBuf,
        cues: Vec<Cue>,
        original: OriginalSubtitles,
        ctx: egui::Context,
    ) -> Result<Self> {
        let (send, updates) = mpsc::channel();
        thread::Builder::new()
            .name("subtitle-optimization".into())
            .spawn(move || {
                let update = |event| {
                    let sent = send.send(event).is_ok();
                    if sent {
                        ctx.request_repaint();
                    }
                    sent
                };
                let optimized = OptimizedCaptions::new(&cues, |percent| {
                    update(Update::Progress((u16::from(percent) * 9 / 10) as u8));
                });
                if optimized.cues.len() < cues.len() {
                    if update(Update::Progress(90)) {
                        update(Update::Finished(optimized.save(&video).map(Some)));
                    }
                } else {
                    update(Update::Finished(Ok(None)));
                }
            })
            .context("Starting subtitle optimization")?;
        Ok(Self {
            original,
            updates,
            percent: 0,
        })
    }

    pub fn poll(&mut self) -> Option<Result<Option<PathBuf>>> {
        loop {
            match self.updates.try_recv() {
                Ok(Update::Progress(percent)) => self.percent = percent,
                Ok(Update::Finished(result)) => return Some(result),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    return Some(Err(anyhow!("Subtitle optimization stopped")));
                }
            }
        }
    }
}
