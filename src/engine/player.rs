use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, bounded, unbounded};

use crate::source::MediaSource;

use super::{
    BitmapFrame, Cue, DecodeMode, Event, HardwareError, Info, Options, Sidecar, TimedPicture,
    captions::{load_sidecar, transcript},
    output::{AudioOutput, Clock, MAX_VOLUME, PlaybackCut, Prepared},
    pipeline,
    stretch::Stretch,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Captions {
    Off,
    Sidecar,
    Track(u32),
}

fn cue_index(cues: &[Cue]) -> Vec<f64> {
    let mut end = f64::NEG_INFINITY;
    cues.iter()
        .map(|cue| {
            end = end.max(cue.end);
            end
        })
        .collect()
}

type Transcript = HashMap<u32, Vec<Cue>>;

struct TranscriptLoad {
    _cancel: crate::worker::Cancellation,
    receive: Receiver<anyhow::Result<Transcript>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Repeat {
    pub start: f64,
    pub end: f64,
}

impl Repeat {
    pub fn new(start: f64, end: f64) -> Option<Self> {
        (start.is_finite() && end.is_finite() && start >= 0.0 && end - start >= 0.08)
            .then_some(Self { start, end })
    }
}

pub const FORWARD_SKIP_LEAD: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForwardSkip {
    from: f64,
    to: f64,
}

impl ForwardSkip {
    pub fn new(from: f64, to: f64) -> Option<Self> {
        (from.is_finite() && from >= 0.0 && to.is_finite() && to > from)
            .then_some(Self { from, to })
    }

    pub fn target(self) -> f64 {
        self.to
    }
}

struct TransitionPreroll {
    session: Session,
    armed: bool,
}

#[derive(Default)]
struct AudioRecovery {
    attempts: usize,
    retry_at: Option<Instant>,
    recovered_at: Option<Instant>,
}

impl AudioRecovery {
    fn schedule(&mut self, now: Instant) -> bool {
        let delays = [250, 750, 1500];
        let Some(delay) = delays.get(self.attempts) else {
            return false;
        };
        self.retry_at = Some(now + Duration::from_millis(*delay));
        self.recovered_at = None;
        true
    }
}

type DecodeJob = Box<dyn FnOnce() + Send>;

// Serialise normal seeks on one per-file worker: the previous job returns
// its indexed reader and AV1 context before the next job checks them out.
// Prerolled transitions run concurrently and never queue behind playback.
#[derive(Default)]
struct Worker(Option<crossbeam_channel::Sender<DecodeJob>>);
impl Worker {
    fn submit(&mut self, mut job: DecodeJob) -> std::io::Result<()> {
        if let Some(tx) = &self.0 {
            match tx.send(job) {
                Ok(()) => return Ok(()),
                Err(err) => job = err.0,
            }
        }
        let (tx, rx) = unbounded::<DecodeJob>();
        thread::Builder::new()
            .name("media-decoder".into())
            .spawn(move || {
                super::av1::enable_reuse();
                job();
                while let Ok(next) = rx.recv() {
                    next();
                }
            })?;
        self.0 = Some(tx);
        Ok(())
    }
}

struct Session {
    frames: Receiver<QueuedPicture>,
    frame_budget: Arc<FrameBudget>,
    audio: Option<Receiver<Prepared>>,
    events: Receiver<Notice>,
    cancel: Arc<AtomicBool>,
}

const FRAME_QUEUE_BYTES: usize = 48 * 1024 * 1024;

#[derive(Default)]
struct FrameBudget {
    used: Mutex<usize>,
    freed: Condvar,
}

impl FrameBudget {
    fn reserve(self: &Arc<Self>, bytes: usize, cancel: &AtomicBool) -> Option<FrameReservation> {
        let used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // An oversized frame must be able to pass through an otherwise empty queue.
        let mut used = self
            .freed
            .wait_while(used, |used| {
                !cancel.load(Ordering::Relaxed)
                    && *used != 0
                    && bytes > FRAME_QUEUE_BYTES.saturating_sub(*used)
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        *used += bytes;
        Some(FrameReservation {
            budget: self.clone(),
            bytes,
        })
    }

    fn cancel(&self, cancel: &AtomicBool) {
        let _used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cancel.store(true, Ordering::Relaxed);
        self.freed.notify_one();
    }
}

struct FrameReservation {
    budget: Arc<FrameBudget>,
    bytes: usize,
}

impl Drop for FrameReservation {
    fn drop(&mut self) {
        *self
            .budget
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) -= self.bytes;
        self.budget.freed.notify_one();
    }
}

struct QueuedPicture {
    picture: TimedPicture,
    _reservation: FrameReservation,
}

enum Notice {
    Pipeline(Event),
    Error(String, bool),
}

impl Drop for Session {
    fn drop(&mut self) {
        self.frame_budget.cancel(&self.cancel);
    }
}

impl Session {
    fn spawn(
        worker: &mut Worker,
        source: Arc<dyn MediaSource>,
        external_audio: Option<PathBuf>,
        options: Options,
        rate: f64,
        load_sidecar: bool,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Self> {
        let (frame_tx, frames) = bounded(5);
        let (audio_tx, audio) = bounded(24);
        let (tx, events) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let frame_budget = Arc::new(FrameBudget::default());
        let worker_budget = frame_budget.clone();
        worker.submit(Box::new(move || {
            if worker_cancel.load(Ordering::Relaxed) {
                return;
            }
            let wake = || wake();
            let mut stretch: Option<Stretch> = None;
            let mut output_error = None;
            let mut audio_connected = true;
            let mut send_audio = |chunk| {
                let mut chunk = Prepared::new(chunk);
                while audio_connected && !worker_cancel.load(Ordering::Relaxed) {
                    match audio_tx.send_timeout(chunk, Duration::from_millis(5)) {
                        Ok(()) => break,
                        Err(crossbeam_channel::SendTimeoutError::Timeout(returned)) => {
                            chunk = returned
                        }
                        Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                            audio_connected = false;
                            break;
                        }
                    }
                }
            };
            let external = external_audio.map(crate::source::LocalFile);
            let result = pipeline::run_session(
                source.as_ref(),
                external.as_ref().map(|source| source as &dyn MediaSource),
                options,
                &worker_cancel,
                load_sidecar,
                |event| {
                    match event {
                        Event::Video(picture) => {
                            let bytes: usize = picture
                                .picture
                                .frame
                                .planes
                                .iter()
                                .map(|p| p.data.capacity())
                                .sum();
                            // Imported surfaces also consume memory while in flight.
                            let bytes = if bytes == 0 {
                                picture.picture.width as usize * picture.picture.height as usize * 3
                                    / if picture.picture.p010 { 1 } else { 2 }
                            } else {
                                bytes
                            };
                            let Some(reservation) = worker_budget.reserve(bytes, &worker_cancel)
                            else {
                                return false;
                            };
                            if frame_tx
                                .send(QueuedPicture {
                                    picture,
                                    _reservation: reservation,
                                })
                                .is_err()
                            {
                                return false;
                            }
                            if frame_tx.len() == 1 {
                                wake();
                            }
                        }
                        Event::Audio(chunk) if rate == 1.0 => send_audio(chunk),
                        Event::Audio(chunk) => {
                            if stretch.as_ref().is_some_and(|s| !s.contiguous(&chunk)) {
                                let mut old = stretch.take().unwrap();
                                old.drain();
                                while let Some(output) = old.pull() {
                                    send_audio(output);
                                }
                            }
                            let dsp = match stretch.as_mut() {
                                Some(dsp) => dsp,
                                None => match Stretch::new(&chunk, rate) {
                                    Ok(dsp) => stretch.insert(dsp),
                                    Err(err) => {
                                        output_error = Some(err);
                                        return false;
                                    }
                                },
                            };
                            dsp.push(&chunk);
                            while let Some(output) = dsp.pull() {
                                send_audio(output);
                            }
                        }
                        event => {
                            if matches!(event, Event::End(_))
                                && let Some(mut dsp) = stretch.take()
                            {
                                dsp.drain();
                                while let Some(output) = dsp.pull() {
                                    send_audio(output);
                                }
                            }
                            if tx.send(Notice::Pipeline(event)).is_err() {
                                return false;
                            }
                            wake();
                        }
                    }
                    true
                },
            );
            if let Some(err) = output_error.or_else(|| result.err())
                && !worker_cancel.load(Ordering::Relaxed)
            {
                let hardware = err.is::<HardwareError>();
                let _ = tx.send(Notice::Error(format!("{err:#}"), hardware));
                wake();
            }
        }))?;
        Ok(Self {
            frames,
            frame_budget,
            audio: Some(audio),
            events,
            cancel,
        })
    }
}

#[derive(Default)]
struct PlaybackStats {
    presented: u64,
    dropped: u64,
    window: Option<(Instant, u64)>,
    fps: f64,
    ready: Duration,
    offset_ms: f64,
    decode_ms: f64,
}

/// Owns playback state and schedules video against the same monotonic clock
/// used at the audio device's predicted presentation time.
pub struct Player {
    worker: Worker,
    stats: PlaybackStats,
    cue_ends: HashMap<Captions, Vec<f64>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    source: Option<Arc<dyn MediaSource>>,
    external_audio: Option<PathBuf>,
    external_audio_confirmed: bool,
    session: Option<Session>,
    audio: Option<AudioOutput>,
    retiring_audio: Option<Receiver<()>>,
    audio_recovery: AudioRecovery,
    clock: Arc<Mutex<Clock>>,
    options: Options,
    user_mode: DecodeMode,
    start_pending: Option<Instant>,
    wants_play: bool,
    preroll: bool,
    decoded_end: Option<f64>,
    reached_end: bool,
    next_frame: Option<QueuedPicture>,
    embedded: HashMap<u32, VecDeque<Cue>>,
    sidecar: Option<Sidecar>,
    pending_sidecar: Option<Receiver<anyhow::Result<(PathBuf, Sidecar)>>>,
    sidecar_path: Option<PathBuf>,
    transcript: Option<Transcript>,
    transcript_load: Option<TranscriptLoad>,
    transcript_origin: Option<f64>,
    pub transcript_error: Option<String>,
    repeat: Option<Repeat>,
    forward_skip: Option<ForwardSkip>,
    forward_seeked: bool,
    transition_preroll: Option<TransitionPreroll>,
    transition_epoch: u64,
    external: bool,
    pub captions: Captions,
    pub info: Option<Box<Info>>,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub volume: f32,
    pub muted: bool,
}

impl Player {
    pub fn new(wake: impl Fn() + Send + Sync + 'static, mode: DecodeMode) -> Self {
        Self {
            worker: Worker::default(),
            stats: PlaybackStats::default(),
            cue_ends: HashMap::new(),
            wake: Arc::new(wake),
            source: None,
            external_audio: None,
            external_audio_confirmed: false,
            session: None,
            audio: None,
            retiring_audio: None,
            audio_recovery: AudioRecovery::default(),
            clock: Arc::default(),
            options: Options::default(),
            user_mode: mode,
            start_pending: None,
            wants_play: false,
            preroll: false,
            decoded_end: None,
            reached_end: false,
            next_frame: None,
            embedded: HashMap::new(),
            sidecar: None,
            pending_sidecar: None,
            sidecar_path: None,
            transcript: None,
            transcript_load: None,
            transcript_origin: None,
            transcript_error: None,
            repeat: None,
            forward_skip: None,
            forward_seeked: false,
            transition_preroll: None,
            transition_epoch: 0,
            external: false,
            captions: Captions::Off,
            info: None,
            error: None,
            notice: None,
            volume: 1.0,
            muted: false,
        }
    }

    pub fn has_source(&self) -> bool {
        self.source.is_some()
    }
    pub fn position(&self) -> f64 {
        self.clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .position_at(Instant::now())
    }
    pub fn duration(&self) -> Option<f64> {
        self.decoded_end
            .or_else(|| self.info.as_ref().and_then(|i| i.duration))
    }
    pub fn is_playing(&self) -> bool {
        self.wants_play
    }
    pub fn is_loading(&self) -> bool {
        self.preroll && self.error.is_none()
    }
    pub fn ended(&self) -> bool {
        self.reached_end
    }
    pub fn rate(&self) -> f64 {
        self.clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rate
    }

    pub fn open(&mut self, source: Arc<dyn MediaSource>, position: f64) {
        self.open_with_tracks(source, position, true, None, None);
    }

    pub fn open_paused(&mut self, source: Arc<dyn MediaSource>, position: f64) {
        self.open_with_tracks(source, position, false, None, None);
    }

    pub fn open_with_tracks(
        &mut self,
        source: Arc<dyn MediaSource>,
        position: f64,
        playing: bool,
        video: Option<u32>,
        audio: Option<u32>,
    ) {
        self.open_with_audio(source, position, playing, video, audio, None);
    }

    pub fn open_with_audio(
        &mut self,
        source: Arc<dyn MediaSource>,
        position: f64,
        playing: bool,
        video: Option<u32>,
        audio: Option<u32>,
        external_audio: Option<PathBuf>,
    ) {
        self.worker = Worker::default();
        self.stats = PlaybackStats::default();
        self.retire_audio();
        self.source = Some(Arc::new(crate::source::CachedSource::new(source)));
        self.audio_recovery = AudioRecovery::default();
        self.external_audio = external_audio;
        self.external_audio_confirmed = false;
        self.info = None;
        self.notice = None;
        self.cue_ends.clear();
        self.sidecar = None;
        self.pending_sidecar = None;
        self.sidecar_path = None;
        self.transcript = None;
        self.transcript_load = None;
        self.transcript_origin = None;
        self.transcript_error = None;
        self.set_repeat(None);
        self.external = false;
        self.captions = Captions::Off;
        self.options = Options {
            position,
            video,
            audio,
            mode: self.user_mode,
            device: self.options.device,
            direct: self.options.direct,
            render_node: self.options.render_node,
            track_fallback: true,
            fast_seek_from: None,
        };
        self.wants_play = playing;
        self.restart(position);
    }

    fn restart(&mut self, position: f64) {
        self.reset_decode(position);
        if let Some(source) = &self.source {
            let load_sidecar = self.sidecar.is_none() && self.pending_sidecar.is_none();
            let rate = self.rate();
            match Session::spawn(
                &mut self.worker,
                source.clone(),
                self.external_audio.clone(),
                self.options,
                rate,
                load_sidecar,
                self.wake.clone(),
            ) {
                Ok(session) => self.start_session(session),
                Err(err) => self.fail(format!("Cannot start playback: {err}")),
            }
        }
    }

    fn reset_decode(&mut self, position: f64) {
        self.forward_skip = None;
        self.cancel_transition_preroll();
        self.freeze();
        self.session = None;
        // Keep the live device for a seek. The frozen clock silences the
        // old feed until Info supplies the replacement queue.
        if !self.wants_play {
            self.retire_audio();
        }
        self.options.position = position;
        self.decoded_end = None;
        self.reached_end = false;
        self.next_frame = None;
        self.embedded.clear();
        self.error = None;
        let mut clock = self
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        clock.position = position;
        clock.start = None;
    }

    fn start_session(&mut self, session: Session) {
        self.session = Some(session);
        self.start_pending = Some(Instant::now());
        self.preroll = true;
    }

    pub fn seek(&mut self, position: f64) {
        self.audio_recovery = AudioRecovery::default();
        if self.has_source() {
            let end = self.duration().unwrap_or(f64::MAX);
            self.restart(position.clamp(0.0, end));
        }
    }

    pub fn seek_manual(&mut self, position: f64) {
        if self.wants_play && self.repeat.is_none() {
            self.options.fast_seek_from = Some(self.position());
        }
        self.seek(position);
        self.options.fast_seek_from = None;
    }

    pub fn play_from(&mut self, position: f64) {
        if self.has_source() {
            self.wants_play = true;
            self.seek(position);
        }
    }

    pub fn finish(&mut self) {
        let end = self.duration().unwrap_or_else(|| self.position());
        self.session = None;
        self.next_frame = None;
        self.start_pending = None;
        self.preroll = false;
        self.finish_at(end);
    }

    fn finish_at(&mut self, end: f64) {
        self.audio_recovery = AudioRecovery::default();
        self.forward_skip = None;
        self.cancel_transition_preroll();
        self.wants_play = false;
        self.reached_end = true;
        self.retire_audio();
        let mut clock = self
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        clock.start = None;
        clock.position = end.max(0.0);
    }

    pub fn repeat(&self) -> Option<Repeat> {
        self.repeat
    }

    pub fn set_repeat(&mut self, repeat: Option<Repeat>) {
        if self.repeat != repeat {
            self.forward_skip = None;
            self.cancel_transition_preroll();
            self.repeat = repeat;
        }
    }

    pub fn forward_skip_pending(&self) -> bool {
        self.forward_skip.is_some()
    }

    pub fn set_forward_skip(&mut self, skip: Option<ForwardSkip>) {
        if self.repeat.is_none() && self.forward_skip != skip {
            self.cancel_transition_preroll();
            self.forward_skip = skip;
        }
    }

    pub fn take_forward_seeked(&mut self) -> bool {
        std::mem::take(&mut self.forward_seeked)
    }

    fn cancel_transition_preroll(&mut self) {
        if self.transition_preroll.take().is_some() {
            self.clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cut = None;
            if let Some(audio) = &self.audio {
                audio.clear_staged();
            }
        }
    }

    fn tick_transition(&mut self) {
        let (from, to, lead, forward) = if let Some(range) = self.repeat {
            (range.end, range.start, 2.0, false)
        } else if let Some(skip) = self.forward_skip {
            (skip.from, skip.to, FORWARD_SKIP_LEAD, true)
        } else {
            return;
        };
        if !self.wants_play || self.preroll || self.error.is_some() {
            return;
        }
        let Some(info) = &self.info else { return };
        let clock = *self
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(anchor) = clock.start else { return };
        let now = Instant::now();
        let position = clock.position_at(now);
        if position < from - lead * clock.rate {
            return;
        }
        if self.transition_preroll.is_none()
            && position < from
            && let Some(source) = &self.source
            && let Ok(session) = Session::spawn(
                &mut Worker::default(),
                source.clone(),
                self.external_audio.clone(),
                Options {
                    position: to,
                    ..self.options
                },
                clock.rate,
                false,
                self.wake.clone(),
            )
        {
            self.transition_preroll = Some(TransitionPreroll {
                session,
                armed: false,
            });
        }
        if let Some(next) = &mut self.transition_preroll
            && !next.armed
            && (info.current_video.is_none() || !next.session.frames.is_empty())
            && (self.audio.is_none()
                || next
                    .session
                    .audio
                    .as_ref()
                    .is_some_and(|audio| !audio.is_empty()))
        {
            self.transition_epoch = self.transition_epoch.wrapping_add(1);
            if let Some(audio) = &self.audio
                && let Some(queue) = next.session.audio.take()
            {
                audio.stage(self.transition_epoch, queue);
            }
            self.clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cut = Some(PlaybackCut {
                start: to,
                end: from,
                epoch: self.transition_epoch,
            });
            next.armed = true;
        }
        if position < from && (forward || !self.decoded_end.is_some_and(|end| position >= end)) {
            return;
        }
        if forward {
            self.forward_skip = None;
            self.forward_seeked = true;
        }
        let next = match self.transition_preroll.take() {
            Some(next) if next.armed => next,
            Some(next) if forward => {
                // The decoder is still preparing the destination. Continue the same work.
                self.reset_decode(to);
                self.start_session(next.session);
                return;
            }
            _ => {
                self.restart(to);
                return;
            }
        };
        // Keep the audio stream and the original wall-clock boundary.
        let boundary =
            anchor + Duration::from_secs_f64(((from - clock.position) / clock.rate).max(0.0));
        {
            let mut clock = self
                .clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            clock.cut = None;
            clock.epoch = self.transition_epoch;
            clock.position = to;
            clock.start = Some(boundary.min(now));
        }
        self.session = Some(next.session);
        self.options.position = to;
        self.next_frame = None;
        self.decoded_end = None;
        self.embedded.clear();
    }

    pub fn play_pause(&mut self) {
        if !self.has_source() {
            return;
        }
        self.audio_recovery = AudioRecovery::default();
        if self.reached_end || self.error.is_some() {
            self.wants_play = true;
            self.seek(if self.reached_end {
                0.0
            } else {
                self.position()
            });
            return;
        }
        if self.wants_play {
            self.wants_play = false;
            self.forward_skip = None;
            self.cancel_transition_preroll();
            self.freeze();
            self.retire_audio();
            self.worker = Worker::default();
            self.session = None;
            self.next_frame = None;
            self.start_pending = None;
            self.preroll = false;
        } else {
            self.wants_play = true;
            self.restart(self.position());
        }
    }

    fn freeze(&self) {
        let mut clock = self
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        clock.position = clock.position_at(Instant::now());
        clock.start = None;
    }

    fn retire_audio(&mut self) {
        if let Some(audio) = self.audio.take() {
            audio.pause();
            let (sent, done) = bounded(1);
            let wake = self.wake.clone();
            crate::worker::foreground("audio-retire", move || {
                drop(audio);
                let _ = sent.send(());
                wake();
            });
            self.retiring_audio = Some(done);
        }
    }

    pub fn set_rate(&mut self, rate: f64) {
        let position = self.position();
        self.clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rate = rate;
        if self.has_source() {
            self.restart(position);
        }
    }

    pub fn configure_decoder(
        &mut self,
        mode: DecodeMode,
        device: Option<u16>,
        direct: bool,
        render_node: Option<u16>,
    ) {
        self.options.render_node = render_node;
        self.user_mode = mode;
        self.options.mode = mode;
        self.options.device = device;
        self.options.direct = direct;
        if self.has_source() {
            self.restart(self.position());
        }
    }

    pub fn select_video(&mut self, index: u32) {
        self.options.video = Some(index);
        self.options.mode = self.user_mode;
        self.restart(self.position());
    }

    pub fn select_audio(&mut self, index: u32) {
        self.external_audio = None;
        self.external_audio_confirmed = false;
        self.notice = None;
        self.options.audio = Some(index);
        self.restart(self.position());
    }

    pub fn select_external_audio(&mut self, path: Option<PathBuf>) {
        if self.has_source() && self.external_audio != path {
            self.external_audio = path;
            self.external_audio_confirmed = false;
            self.notice = None;
            self.restart(self.position());
        }
    }

    pub fn external_audio_path(&self) -> Option<&Path> {
        self.external_audio.as_deref()
    }

    pub fn active_external_audio_path(&self) -> Option<&Path> {
        self.external_audio
            .as_deref()
            .filter(|_| self.external_audio_confirmed)
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, MAX_VOLUME);
        self.muted = self.volume == 0.0;
        self.apply_volume();
    }

    pub fn voice_boost(&self) -> bool {
        self.clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .voice
    }

    pub fn set_voice_boost(&mut self, enabled: bool) {
        self.clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .voice = enabled;
    }

    pub fn restore_volume(&mut self, volume: f32, muted: bool) {
        self.volume = volume.clamp(0.0, MAX_VOLUME);
        self.muted = muted || self.volume == 0.0;
        self.apply_volume();
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if !self.muted && self.volume == 0.0 {
            self.volume = 0.5;
        }
        self.apply_volume();
    }

    fn apply_volume(&self) {
        self.clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .volume = if self.muted { 0.0 } else { self.volume };
    }

    pub fn load_captions(&mut self, path: &Path) {
        let path = path.to_owned();
        let (send, receive) = bounded(1);
        let wake = self.wake.clone();
        self.pending_sidecar = Some(receive);
        crate::worker::foreground("sidecar-reader", move || {
            let _ = send.send(load_sidecar(&path).map(|cues| (path, cues)));
            wake();
        });
    }

    pub fn has_sidecar(&self) -> bool {
        self.sidecar.is_some()
    }

    pub fn sidecar_path(&self) -> Option<&Path> {
        self.sidecar_path.as_deref()
    }

    pub fn read_transcript(&mut self) {
        let Some((source, info)) = self.source.as_ref().zip(self.info.as_ref()) else {
            return;
        };
        if info.captions.is_empty() || self.transcript_origin == Some(info.start) {
            return;
        }
        self.transcript_origin = Some(info.start);
        self.transcript = None;
        self.transcript_error = None;
        let origin = info.start;
        let (send, receive) = bounded(1);
        let guard = crate::worker::Cancellation::default();
        let cancel = guard.flag();
        self.transcript_load = Some(TranscriptLoad {
            _cancel: guard,
            receive,
        });
        let wake = self.wake.clone();
        let source = source.clone();
        crate::worker::detached("transcript", move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                transcript(source.as_ref(), origin, &cancel)
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Cannot index subtitles in this file")));
            let _ = send.send(result);
            wake();
        });
    }

    pub fn transcript_loading(&self) -> bool {
        self.transcript_load.is_some()
    }

    pub fn has_text_cues(&self, track: Captions) -> bool {
        match track {
            Captions::Track(_) => true,
            Captions::Sidecar => matches!(self.sidecar, Some(Sidecar::Text(_))),
            Captions::Off => false,
        }
    }

    pub fn captions_loading(&self) -> bool {
        self.pending_sidecar.is_some()
    }

    pub fn cues(&self, track: Captions) -> &[Cue] {
        match track {
            Captions::Track(id) => self
                .transcript
                .as_ref()
                .and_then(|tracks| tracks.get(&id))
                .map_or(&[], Vec::as_slice),
            Captions::Sidecar => self.sidecar.as_ref().map_or(&[], Sidecar::cues),
            Captions::Off => &[],
        }
    }

    // Monotone prefix maxima preserve overlaps (including long-lived cues)
    // while skipping the entire expired prefix with one binary search.
    pub fn cue_start(&self, track: Captions, time: f64) -> usize {
        self.cue_ends
            .get(&track)
            .map_or(0, |ends| ends.partition_point(|&end| end <= time))
    }

    pub fn caption_at(&self, time: f64) -> Option<String> {
        let mut active = Vec::new();
        if self.captions == Captions::Sidecar
            && let Some(Sidecar::Text(cues)) = &self.sidecar
        {
            let until = cues.partition_point(|cue| cue.start <= time);
            active.extend(
                cues[self.cue_start(self.captions, time).min(until)..until]
                    .iter()
                    .filter(|c| c.end > time)
                    .map(|cue| cue.text.as_str()),
            );
        } else if let Captions::Track(index) = self.captions {
            if let Some(cues) = self
                .transcript
                .as_ref()
                .and_then(|tracks| tracks.get(&index))
            {
                let until = cues.partition_point(|cue| cue.start <= time);
                active.extend(
                    cues[self.cue_start(self.captions, time).min(until)..until]
                        .iter()
                        .filter(|cue| cue.end > time)
                        .map(|cue| cue.text.as_str()),
                );
            } else if let Some(cues) = self.embedded.get(&index) {
                active.extend(
                    cues.iter()
                        .filter(|cue| cue.start <= time && cue.end > time)
                        .map(|cue| cue.text.as_str()),
                );
            }
        }
        (!active.is_empty()).then(|| active.join("\n"))
    }

    pub fn bitmap_at(&mut self, time: f64) -> Option<Arc<BitmapFrame>> {
        if self.captions == Captions::Sidecar
            && let Some(Sidecar::Bitmap(track)) = &mut self.sidecar
        {
            track.frame_at(time)
        } else {
            None
        }
    }

    fn fail(&mut self, message: String) {
        self.audio_recovery = AudioRecovery::default();
        self.forward_skip = None;
        self.cancel_transition_preroll();
        self.error = Some(message);
        self.wants_play = false;
        self.start_pending = None;
        self.preroll = false;
        self.freeze();
        self.retire_audio();
        self.session = None;
    }

    fn audio_output_failed(&mut self, reason: &str) {
        log::error!("Audio output failed at {:.3}s: {reason}", self.position());
        if self.wants_play && self.audio_recovery.schedule(Instant::now()) {
            self.notice = Some("Reconnecting audio…".into());
        } else {
            self.notice = Some(format!(
                "Audio unavailable after reconnect attempts: {reason}. Pause and resume to retry."
            ));
        }
        self.cancel_transition_preroll();
        self.forward_skip = None;
        self.retire_audio();
    }

    fn poll_captions(&mut self) {
        if let Some(load) = &self.transcript_load {
            match load.receive.try_recv() {
                Ok(Ok(tracks)) => {
                    for (&id, cues) in &tracks {
                        self.cue_ends.insert(Captions::Track(id), cue_index(cues));
                    }
                    self.transcript = Some(tracks);
                    self.transcript_load = None;
                }
                Ok(Err(err)) => {
                    self.transcript_error = Some(format!("{err:#}"));
                    self.transcript_load = None;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => self.transcript_load = None,
                Err(crossbeam_channel::TryRecvError::Empty) => {}
            }
        }
        if let Some(pending) = &self.pending_sidecar {
            match pending.try_recv() {
                Ok(Ok((path, sidecar))) => {
                    self.cue_ends
                        .insert(Captions::Sidecar, cue_index(sidecar.cues()));
                    self.sidecar = Some(sidecar);
                    self.sidecar_path = Some(path);
                    self.external = true;
                    self.captions = Captions::Sidecar;
                    self.pending_sidecar = None;
                }
                Ok(Err(err)) => {
                    self.notice = Some(format!("{err:#}"));
                    self.pending_sidecar = None;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => self.pending_sidecar = None,
                Err(crossbeam_channel::TryRecvError::Empty) => {}
            }
        }
    }
    pub fn tick(&mut self) -> Option<TimedPicture> {
        self.poll_captions();
        if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.failed.load(Ordering::Relaxed))
        {
            self.audio_output_failed("Audio device stopped");
        }
        if let Some(retiring) = &self.retiring_audio {
            if matches!(
                retiring.try_recv(),
                Err(crossbeam_channel::TryRecvError::Empty)
            ) {
                return None;
            }
            self.retiring_audio = None;
        }
        if self
            .audio_recovery
            .retry_at
            .is_some_and(|due| Instant::now() >= due)
        {
            self.audio_recovery.retry_at = None;
            self.audio_recovery.attempts += 1;
            log::info!(
                "Reconnecting audio, attempt {} at {:.3}s",
                self.audio_recovery.attempts,
                self.position()
            );
            self.restart(self.position());
        }
        if self
            .audio_recovery
            .recovered_at
            .is_some_and(|since| since.elapsed() >= Duration::from_secs(30))
        {
            self.audio_recovery = AudioRecovery::default();
        }
        self.tick_transition();
        while let Some(event) = self.session.as_ref().and_then(|s| s.events.try_recv().ok()) {
            match event {
                Notice::Pipeline(Event::Info(info)) => {
                    if let Some(position) = info.seek_landing {
                        self.forward_seeked = true;
                        self.options.position = position;
                        self.clock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .position = position;
                    }
                    self.options.video = info.current_video;
                    self.external_audio_confirmed = info.external_audio.is_some();
                    if info.external_audio.is_none() {
                        self.external_audio = None;
                        self.options.audio = info.current_audio;
                    }
                    self.options.track_fallback = false;
                    let rx = self.session.as_mut().and_then(|s| s.audio.take());
                    if self.wants_play
                        && (info.current_audio.is_some() || info.external_audio.is_some())
                        && let Some(rx) = rx
                    {
                        if let Some(audio) = self.audio.as_mut() {
                            self.transition_epoch = self.transition_epoch.wrapping_add(1);
                            audio.replace(self.transition_epoch, rx);
                            self.clock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .epoch = self.transition_epoch;
                        } else {
                            let opening = Instant::now();
                            match AudioOutput::open(rx, self.clock.clone()) {
                                Ok(audio) => {
                                    log::debug!("Audio output opened in {:.1?}", opening.elapsed());
                                    self.audio = Some(audio);
                                    if self.audio_recovery.attempts > 0 {
                                        log::info!("Audio reconnected at {:.3}s", self.position());
                                        self.audio_recovery.recovered_at = Some(Instant::now());
                                        if self.notice.as_deref() == Some("Reconnecting audio…") {
                                            self.notice = None;
                                        }
                                    }
                                }
                                Err(error) => self.audio_output_failed(&format!("{error:#}")),
                            }
                        }
                    } else if info.current_audio.is_none() && info.external_audio.is_none() {
                        self.retire_audio();
                    }
                    self.info = Some(info);
                }
                Notice::Pipeline(Event::Caption(id, cue)) => {
                    let time = self.position();
                    let cues = self.embedded.entry(id).or_default();
                    cues.retain(|cue| cue.end > time);
                    if cues.len() >= 256 {
                        cues.pop_front();
                    }
                    cues.push_back(cue);
                }
                Notice::Pipeline(Event::Sidecar(path, sidecar))
                    if !self.external && self.sidecar.is_none() =>
                {
                    self.cue_ends
                        .insert(Captions::Sidecar, cue_index(sidecar.cues()));
                    self.sidecar = Some(sidecar);
                    self.sidecar_path = Some(path);
                }
                Notice::Pipeline(Event::Notice(message)) => self.notice = Some(message),
                Notice::Pipeline(Event::End(end)) => self.decoded_end = Some(end),
                Notice::Pipeline(_) => {}
                Notice::Error(message, true)
                    if matches!(self.options.mode, DecodeMode::Auto | DecodeMode::Eco) =>
                {
                    let position = self.position();
                    self.notice = Some(format!("{message}. Switching to software decoding."));
                    self.options.mode = DecodeMode::Software;
                    self.restart(position);
                    return None;
                }
                Notice::Error(message, _) => {
                    self.fail(message);
                    return None;
                }
            }
        }
        let session = self.session.as_ref()?;
        // The reused device may still refer to the outgoing queue while the
        // new worker is opening. Never start the new clock from those samples.
        if self.start_pending.is_some() && session.audio.is_some() {
            return None;
        }
        let mut time = self.position();
        if self.next_frame.is_none() {
            self.next_frame = session.frames.try_recv().ok();
        }
        let mut frame = None;
        let audio_only = self
            .info
            .as_ref()
            .is_some_and(|i| i.current_video.is_none());
        let audio_queued = self.audio.as_ref().map_or(0, AudioOutput::queued);
        if let Some(started) = self.start_pending
            && (self.next_frame.is_some()
                || self.decoded_end.is_some()
                || (audio_only && audio_queued >= 2)
                || audio_queued >= 24
                || (audio_only
                    && self.audio.is_none()
                    && started.elapsed() >= Duration::from_millis(120)))
        {
            self.stats.ready = started.elapsed();
            log::debug!("First frame ready in {:.1?}", self.stats.ready);
            self.stats.window = None;
            self.start_pending = None;
            self.preroll = false;
            if self.wants_play {
                let mut clock = self
                    .clock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let lead = self.audio.as_ref().map_or(Duration::ZERO, |a| {
                    (a.latency() + Duration::from_millis(5))
                        .clamp(Duration::from_millis(10), Duration::from_millis(80))
                });
                clock.start = Some(Instant::now() + lead);
                time = clock.position;
            } else {
                frame = self.next_frame.take().map(|p| p.picture);
            }
        }
        while self
            .next_frame
            .as_ref()
            .is_some_and(|p| self.wants_play && p.picture.time <= time + 0.006)
        {
            if frame.is_some() {
                self.stats.dropped += 1;
            }
            frame = self.next_frame.take().map(|p| p.picture);
            self.next_frame = session.frames.try_recv().ok();
        }
        if let Some(shown) = &frame {
            let ms = shown.decode_time.as_secs_f64() * 1000.;
            self.stats.decode_ms = if self.stats.decode_ms == 0. {
                ms
            } else {
                self.stats.decode_ms * 0.9 + ms * 0.1
            };
            self.stats.offset_ms = (shown.time - time) * 1000.0;
            self.stats.presented += 1;
            let (start, count) = *self
                .stats
                .window
                .get_or_insert_with(|| (Instant::now(), self.stats.presented));
            if start.elapsed() >= Duration::from_millis(750) {
                self.stats.fps =
                    (self.stats.presented - count) as f64 / start.elapsed().as_secs_f64();
                self.stats.window = None;
            }
        }
        if let Some(end) = self.decoded_end
            && time >= end
            && self.next_frame.is_none()
        {
            self.finish_at(end);
        }
        frame
    }

    pub fn diagnostics(&self) -> String {
        let Some(info) = &self.info else {
            return "Opening media…".into();
        };
        let video = info
            .video
            .iter()
            .find(|t| Some(t.index) == info.current_video);
        let audio = info.external_audio.as_ref().or_else(|| {
            info.audio
                .iter()
                .find(|t| Some(t.index) == info.current_audio)
        });
        let v = video.map_or_else(
            || "—".into(),
            |t| {
                format!(
                    "{}  {}×{}  {:.2} fps",
                    t.codec,
                    t.width.unwrap_or_default(),
                    t.height.unwrap_or_default(),
                    t.video
                        .as_ref()
                        .and_then(|d| d.frame_rate)
                        .unwrap_or_default()
                )
            },
        );
        let a = audio.map_or_else(
            || "—".into(),
            |t| {
                format!(
                    "{}  {} Hz  {} ch",
                    t.codec,
                    t.sample_rate.unwrap_or_default(),
                    t.channels.unwrap_or_default()
                )
            },
        );
        let s = &self.stats;
        let (queued, bytes) = self.session.as_ref().map_or((0, 0), |session| {
            (
                session.frames.len() + usize::from(self.next_frame.is_some()),
                *session
                    .frame_budget
                    .used
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
        });
        let latency = self.audio.as_ref().map_or(0, |a| a.latency().as_millis());
        format!(
            "Video   {v}\nDecode  {}  {:.2} ms/frame\nDisplay {:.1} fps   skipped {}\nVideo vs clock  {:+.1} ms\nReady   {} ms   buffer {} frames / {:.1} MiB\nAudio   {a}   device {} ms",
            info.backend.unwrap_or("—"),
            s.decode_ms,
            s.fps,
            s.dropped,
            s.offset_ms,
            s.ready.as_millis(),
            queued,
            bytes as f64 / 1048576.,
            latency
        )
    }

    pub fn repaint_after(&self) -> Option<Duration> {
        if self.preroll {
            return Some(Duration::from_millis(25));
        }
        if !self.wants_play {
            return None;
        }
        let seconds = self.next_frame.as_ref().map_or(0.04, |f| {
            (f.picture.time - self.position() - 0.012) / self.rate()
        });
        let boundary = self
            .repeat
            .map(|range| range.end)
            .or(self.forward_skip.map(|skip| skip.from));
        let seconds = boundary.map_or(seconds, |end| {
            seconds.min((end - self.position()) / self.rate())
        });
        Some(Duration::from_secs_f64(seconds.clamp(0.002, 0.04)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_index_preserves_overlapping_lines_and_gaps() {
        let mut player = Player::new(|| {}, DecodeMode::Software);
        let cues = vec![
            Cue {
                start: 0.,
                end: 10.,
                text: "long".into(),
            },
            Cue {
                start: 2.,
                end: 3.,
                text: "short".into(),
            },
            Cue {
                start: 20.,
                end: 21.,
                text: "last".into(),
            },
        ];
        player.captions = Captions::Sidecar;
        player.cue_ends.insert(player.captions, cue_index(&cues));
        player.sidecar = Some(Sidecar::Text(cues));
        assert_eq!(player.caption_at(2.).as_deref(), Some("long\nshort"));
        assert_eq!(player.caption_at(4.).as_deref(), Some("long"));
        assert_eq!(player.caption_at(10.), None);
        assert_eq!(player.caption_at(20.).as_deref(), Some("last"));
    }

    #[test]
    fn audio_reconnect_retries_are_delayed_and_bounded() {
        let now = Instant::now();
        let mut recovery = AudioRecovery::default();
        for (attempt, delay) in [250, 750, 1500].into_iter().enumerate() {
            assert!(recovery.schedule(now));
            assert_eq!(recovery.retry_at, Some(now + Duration::from_millis(delay)));
            recovery.retry_at = None;
            recovery.attempts = attempt + 1;
        }
        assert!(!recovery.schedule(now));
        assert!(recovery.retry_at.is_none());
    }

    #[test]
    #[ignore = "requires RIVPLAYER_FIXTURES and an isolated ALSA device"]
    fn failed_audio_output_reconnects_and_preserves_playback_settings() {
        let path = PathBuf::from(std::env::var_os("RIVPLAYER_FIXTURES").unwrap())
            .join("bbb-320x240-2video-2audio.mp4");
        let mut player = Player::new(|| {}, DecodeMode::Software);
        player.open(Arc::new(crate::source::LocalFile(path)), 0.5);
        player.set_rate(1.25);
        player.restore_volume(0.65, false);
        player.set_voice_boost(true);
        player.set_repeat(Repeat::new(0.5, 6.0));
        let mut failures = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            player.tick();
            assert!(player.error.is_none(), "{:?}", player.error);
            if !player.is_loading()
                && player.position() > 0.7
                && let Some(audio) = &player.audio
            {
                if player.audio_recovery.recovered_at.is_some() {
                    assert!(player.is_playing());
                    assert!(player.notice.is_none(), "{:?}", player.notice);
                    assert_eq!(player.rate(), 1.25);
                    assert_eq!(player.volume, 0.65);
                    assert!(player.voice_boost());
                    assert_eq!(player.repeat(), Repeat::new(0.5, 6.0));
                    assert_eq!(player.audio_recovery.attempts, failures);
                    if failures == 2 {
                        return;
                    }
                }
                if failures == 0 || player.audio_recovery.recovered_at.is_some() {
                    audio.failed.store(true, Ordering::Relaxed);
                    failures += 1;
                }
            }
            thread::sleep(Duration::from_millis(3));
        }
        panic!(
            "Audio did not recover after {failures} simulated failures: {:?}",
            player.notice
        );
    }

    #[test]
    #[ignore = "requires an isolated ALSA device"]
    fn repeated_seeks_keep_one_device_and_replace_old_audio() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/av1-opus.mkv");
        let mut player = Player::new(|| {}, DecodeMode::Software);
        player.open(Arc::new(crate::source::LocalFile(path)), 0.);
        let mut device = None;
        for target in [0., 1.125, 2.25, 0.5, 1.75] {
            if target > 0. {
                player.seek(0.25);
                player.seek(target);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(frame) = player.tick() {
                    assert!((frame.time - target).abs() < 0.04);
                    let audio = player.audio.as_ref().unwrap();
                    assert!(Arc::ptr_eq(
                        device.get_or_insert_with(|| audio.failed.clone()),
                        &audio.failed
                    ));
                    break;
                }
                assert!(
                    player.error.is_none() && Instant::now() < deadline,
                    "{:?}",
                    player.error
                );
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    #[test]
    fn frame_budget_resumes_after_release_and_wakes_on_cancel() {
        let budget = Arc::new(FrameBudget::default());
        let cancel = AtomicBool::new(false);
        let first = budget.reserve(FRAME_QUEUE_BYTES / 2, &cancel).unwrap();
        let second = budget.reserve(FRAME_QUEUE_BYTES / 2, &cancel).unwrap();
        thread::scope(|scope| {
            let (sent, result) = bounded(1);
            let budget = &budget;
            let cancel = &cancel;
            scope.spawn(move || {
                let _ = sent.send(budget.reserve(1, cancel));
            });
            assert!(result.recv_timeout(Duration::from_millis(20)).is_err());
            drop(first);
            assert!(
                result
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap()
                    .is_some()
            );
        });
        drop(second);

        let oversized = budget.reserve(FRAME_QUEUE_BYTES + 1, &cancel).unwrap();
        thread::scope(|scope| {
            let (sent, result) = bounded(1);
            let budget = &budget;
            let cancel = &cancel;
            scope.spawn(move || {
                let _ = sent.send(budget.reserve(1, cancel));
            });
            let was_blocked = result.recv_timeout(Duration::from_millis(20)).is_err();
            budget.cancel(cancel);
            assert!(was_blocked);
            assert!(
                result
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap()
                    .is_none()
            );
        });
        drop(oversized);
        assert_eq!(
            *budget
                .used
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            0
        );
    }
}
