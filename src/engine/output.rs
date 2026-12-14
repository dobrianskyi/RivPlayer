use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use crossbeam_channel::Receiver;

use super::{AudioChunk, voice::Voice};

pub const MAX_VOLUME: f32 = 2.0;

fn apply_volume(sample: f32, volume: f32) -> f32 {
    let amplified = sample * volume;
    if volume <= 1.0 {
        return amplified.clamp(-1.0, 1.0);
    }

    // Compress only the highest peaks and blend in the knee as boost increases.
    let headroom = 0.15 * (volume - 1.0);
    let knee = 1.0 - headroom;
    let peak = amplified.abs() - knee;
    if peak > 0.0 {
        (1.0 - headroom * (headroom / (headroom + peak))).copysign(amplified)
    } else {
        amplified
    }
}

#[derive(Clone, Copy)]
pub struct Clock {
    pub position: f64,
    pub start: Option<Instant>,
    pub rate: f64,
    pub volume: f32,
    pub voice: bool,
    pub epoch: u64,
    pub cut: Option<PlaybackCut>,
}

#[derive(Clone, Copy)]
pub(super) struct PlaybackCut {
    pub start: f64,
    pub end: f64,
    pub epoch: u64,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            position: 0.0,
            start: None,
            rate: 1.0,
            volume: 1.0,
            voice: false,
            epoch: 0,
            cut: None,
        }
    }
}

impl Clock {
    pub fn position_at(self, now: Instant) -> f64 {
        self.start.map_or(self.position, |start| {
            self.position + now.saturating_duration_since(start).as_secs_f64() * self.rate
        })
    }

    fn audio_position(self, time: f64) -> (f64, u64) {
        match self.cut {
            Some(cut) if time >= cut.end => (cut.start + (time - cut.end), cut.epoch),
            _ => (time, self.epoch),
        }
    }
}

pub struct AudioOutput {
    stream: Stream,
    queue: Receiver<Prepared>,
    pub failed: Arc<AtomicBool>,
    staged: StagedAudio,
    replacement: StagedAudio,
    latency_us: Arc<AtomicU64>,
}

type StagedAudio = Arc<Mutex<Option<(u64, Receiver<Prepared>)>>>;

impl AudioOutput {
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    // A seek replaces the current timeline. A loop can independently stage
    // its next feed before the first callback of the new timeline.
    pub fn replace(&mut self, epoch: u64, queue: Receiver<Prepared>) {
        self.clear_staged();
        self.queue = queue.clone();
        *self
            .replacement
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((epoch, queue));
    }

    pub fn latency(&self) -> Duration {
        Duration::from_micros(self.latency_us.load(Ordering::Relaxed))
    }

    pub fn pause(&self) {
        let _ = self.stream.pause();
    }

    pub fn stage(&self, epoch: u64, queue: Receiver<Prepared>) {
        *self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((epoch, queue));
    }

    pub fn clear_staged(&self) {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    pub fn open(rx: Receiver<Prepared>, clock: Arc<Mutex<Clock>>) -> Result<Self> {
        let device = cpal::default_host()
            .default_output_device()
            .context("No default audio output device")?;
        let supported = device.default_output_config()?;
        let format = supported.sample_format();
        let mut config = supported.config();
        if let cpal::SupportedBufferSize::Range { min, max } = *supported.buffer_size() {
            config.buffer_size = cpal::BufferSize::Fixed((config.sample_rate / 50).clamp(min, max));
        }
        let failed = Arc::new(AtomicBool::new(false));
        let staged = StagedAudio::default();
        let replacement = StagedAudio::default();
        let latency_us = Arc::new(AtomicU64::new(20_000));
        let epoch = clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .epoch;
        let open = |config: &StreamConfig| -> Result<Stream> {
            let rx = rx.clone();
            let clock = clock.clone();
            let failed = failed.clone();
            let staged = staged.clone();
            let input = AudioInput {
                epoch,
                rx,
                staged,
                replacement: replacement.clone(),
                latency_us: latency_us.clone(),
            };
            Ok(match format {
                SampleFormat::F32 => build::<f32>(&device, config, input, clock, failed),
                SampleFormat::F64 => build::<f64>(&device, config, input, clock, failed),
                SampleFormat::I16 => build::<i16>(&device, config, input, clock, failed),
                SampleFormat::I32 => build::<i32>(&device, config, input, clock, failed),
                SampleFormat::U16 => build::<u16>(&device, config, input, clock, failed),
                _ => bail!("Unsupported audio output format {format}"),
            }?)
        };
        let stream = open(&config).or_else(|err| {
            if config.buffer_size == cpal::BufferSize::Default {
                Err(err)
            } else {
                open(&supported.config())
            }
        })?;
        stream.play()?;
        Ok(Self {
            stream,
            failed,
            queue: rx,
            staged,
            replacement,
            latency_us,
        })
    }
}

struct AudioInput {
    epoch: u64,
    rx: Receiver<Prepared>,
    staged: StagedAudio,
    replacement: StagedAudio,
    latency_us: Arc<AtomicU64>,
}

// Compute channel routing once on the decoder thread, after time stretching.
pub(super) struct Prepared {
    time: f64,
    rate: f64,
    center: bool,
    // Front pair, isolated dialogue, surround contribution.
    frames: Vec<[f32; 4]>,
}
impl Prepared {
    pub(super) fn new(chunk: AudioChunk) -> Self {
        let s = chunk.samples;
        let n = s.channels;
        let (l, r) = s.layout.front.unwrap_or((0, usize::from(n > 1)));
        let center = s.layout.center.filter(|&c| n > 2 && c < n);
        let extra: Vec<_> = (0..n)
            .filter(|&c| c != l && c != r && Some(c) != center)
            .collect();
        let weight = 0.5 / n.saturating_sub(2).max(1) as f32;
        let frames = s
            .data
            .chunks_exact(n)
            .map(|frame| {
                let get = |c: usize| if frame[c].is_finite() { frame[c] } else { 0. };
                [
                    get(l),
                    get(r),
                    center.map_or(0., get),
                    extra.iter().copied().map(get).sum::<f32>() * weight,
                ]
            })
            .collect();
        Self {
            time: chunk.time,
            rate: s.rate.into(),
            center: center.is_some(),
            frames,
        }
    }
}

impl Prepared {
    /// Whether `next` continues this chunk without a gap at the playback rate.
    fn joins(&self, next: &Self, rate: f64) -> bool {
        self.rate == next.rate
            && ((next.time - self.time) / rate * self.rate - self.frames.len() as f64).abs() < 0.5
    }
}

// Windowed sinc lookup built before CPAL starts. The pass band narrows when
// downsampling. The kernel reads across packet boundaries; where a neighbour
// is missing (start, seek, underrun) the truncated kernel is renormalized.
const LOBES: usize = 12;
const RESOLUTION: usize = 512;
fn kernel() -> Vec<f32> {
    (0..=LOBES * RESOLUTION)
        .map(|i| {
            if i == 0 {
                return 1.;
            }
            let x = std::f32::consts::PI * i as f32 / RESOLUTION as f32;
            x.sin() / x * (0.5 + 0.5 * (x / LOBES as f32).cos())
        })
        .collect()
}

/// Source frames the kernel reads on each side of the output position.
fn reach(ratio: f64) -> usize {
    (LOBES as f64 / ratio.min(1.)).ceil() as usize
}

/// `index` addresses `frames`; `prior` and `next` are its contiguous neighbours.
fn resample(
    [prior, frames, next]: [&[[f32; 4]]; 3],
    index: f64,
    ratio: f64,
    table: &[f32],
) -> [f32; 4] {
    let i = index as usize;
    if ratio == 1. && index == i as f64 {
        return frames[i];
    }
    let cutoff = ratio.min(1.);
    let radius = reach(ratio) as isize;
    let len = frames.len() as isize;
    let mut out = [0.; 4];
    let mut total = 0.;
    for k in i as isize - radius..=i as isize + radius {
        // A negative offset wraps past every slice length and reads as absent.
        let frame = if k < 0 {
            prior.get((prior.len() as isize + k) as usize)
        } else if k < len {
            frames.get(k as usize)
        } else {
            next.get((k - len) as usize)
        };
        let Some(frame) = frame else { continue };
        let at = (k as f64 - index).abs() * cutoff * RESOLUTION as f64;
        let slot = at as usize;
        let (Some(&a), Some(&b)) = (table.get(slot), table.get(slot + 1)) else {
            continue;
        };
        let weight = a + (b - a) * (at - slot as f64) as f32;
        total += weight;
        for c in 0..4 {
            out[c] += weight * frame[c];
        }
    }
    if !total.is_finite() || total.abs() < 0.25 {
        return frames[i];
    }
    out.map(|v| v / total)
}

struct Feed {
    epoch: u64,
    queue: Receiver<Prepared>,
    pending: Option<Prepared>,
    // Neighbours of `pending` for the resampling kernel.
    prior: Option<Prepared>,
    next: Option<Prepared>,
}
impl Feed {
    fn new(epoch: u64, queue: Receiver<Prepared>) -> Self {
        Self {
            epoch,
            queue,
            pending: None,
            prior: None,
            next: None,
        }
    }
}
fn build<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: &StreamConfig,
    input: AudioInput,
    clock: Arc<Mutex<Clock>>,
    failed: Arc<AtomicBool>,
) -> Result<Stream, cpal::BuildStreamError> {
    let channels = usize::from(config.channels);
    let sample_rate = f64::from(config.sample_rate);
    let mut feed = Feed::new(input.epoch, input.rx);
    let mut previous: Option<Feed> = None;
    let mut voice = Voice::new(sample_rate as f32);
    let table = kernel();
    device.build_output_stream(
        config,
        move |output: &mut [T], info| {
            output.fill(T::EQUILIBRIUM);
            let Ok(guard) = clock.try_lock() else {
                return;
            };
            let state = *guard;
            drop(guard);
            if feed.epoch != state.epoch
                && let Ok(mut next) = input.replacement.try_lock()
                && next.as_ref().is_some_and(|(id, _)| *id == state.epoch)
                && let Some((epoch, queue)) = next.take()
            {
                previous = None;
                feed = Feed::new(epoch, queue);
                voice = Voice::new(sample_rate as f32);
            }
            let timestamp = info.timestamp();
            let latency = timestamp
                .playback
                .duration_since(&timestamp.callback)
                .unwrap_or_default()
                .min(Duration::from_millis(500));
            input
                .latency_us
                .store(latency.as_micros() as u64, Ordering::Relaxed);
            let Some(anchor) = state.start else {
                return;
            };
            let render_at = Instant::now() + latency;
            let offset = if render_at >= anchor {
                render_at.duration_since(anchor).as_secs_f64()
            } else {
                -anchor.duration_since(render_at).as_secs_f64()
            };
            let mut time = state.position + offset * state.rate;
            let step = state.rate / sample_rate;
            for frame in output.chunks_exact_mut(channels) {
                if time >= state.position {
                    let (media_time, epoch) = state.audio_position(time);
                    if feed.epoch != epoch {
                        if let Some(other) = &mut previous
                            && other.epoch == epoch
                        {
                            std::mem::swap(&mut feed, other);
                        } else if let Ok(mut staged) = input.staged.try_lock()
                            && staged.as_ref().is_some_and(|(id, _)| *id == epoch)
                            && let Some((_, queue)) = staged.take()
                        {
                            previous = Some(std::mem::replace(&mut feed, Feed::new(epoch, queue)));
                        } else {
                            time += step;
                            continue;
                        }
                    }
                    loop {
                        if feed.pending.is_none() {
                            feed.pending = feed.next.take().or_else(|| feed.queue.try_recv().ok());
                        }
                        let Some(chunk) = feed.pending.as_ref() else {
                            break;
                        };
                        let index = (media_time - chunk.time) / state.rate * chunk.rate;
                        let count = chunk.frames.len();
                        if index >= count as f64 {
                            feed.prior = feed.pending.take();
                            continue;
                        }
                        if index >= 0. {
                            let ratio = sample_rate / chunk.rate;
                            if feed.next.is_none() && index as usize + reach(ratio) >= count {
                                feed.next = feed.queue.try_recv().ok();
                            }
                            let prior = feed
                                .prior
                                .as_ref()
                                .filter(|prior| prior.joins(chunk, state.rate))
                                .map_or(&[][..], |prior| &prior.frames);
                            let next = feed
                                .next
                                .as_ref()
                                .filter(|next| chunk.joins(next, state.rate))
                                .map_or(&[][..], |next| &next.frames);
                            let [left, right, dialogue, extra] =
                                resample([prior, &chunk.frames, next], index, ratio, &table);
                            let center = chunk.center.then_some(dialogue);
                            let mix = center.unwrap_or_default() * std::f32::consts::FRAC_1_SQRT_2
                                + extra;
                            let wet = voice.process(
                                [left + mix, right + mix],
                                [left, right],
                                center,
                                state.voice,
                            );
                            for (ch, out) in frame.iter_mut().enumerate().take(2) {
                                let val = if channels == 1 {
                                    (wet[0] + wet[1]) * 0.5
                                } else {
                                    wet[ch]
                                };
                                *out = T::from_sample(
                                    voice
                                        .limit(val * state.volume, apply_volume(val, state.volume)),
                                );
                            }
                        }
                        break;
                    }
                }
                time += step;
            }
        },
        move |err| {
            if matches!(err, cpal::StreamError::BufferUnderrun) {
                log::warn!("Audio output: {err}; backend recovery in progress");
                return;
            }
            if !failed.swap(true, Ordering::Relaxed) {
                log::warn!("Audio output: {err}");
            }
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_preserves_dc_and_rejects_above_nyquist() {
        let table = kernel();
        let dc = vec![[0.7; 4]; 128];
        let alone = |frames| [&[][..], frames, &[][..]];
        assert_eq!(resample(alone(&dc), 0.5, 1., &[]), dc[0]);
        let high: Vec<_> = (0..128)
            .map(|i| [if i % 2 == 0 { 1. } else { -1. }; 4])
            .collect();
        for pos in [0., 32.3, 127.8] {
            assert!((resample(alone(&dc), pos, 0.5, &table)[0] - 0.7).abs() < 1e-5);
        }
        assert!(resample(alone(&high), 64., 0.5, &table)[0].abs() < 0.001);
    }

    #[test]
    fn resampling_is_continuous_across_packets() {
        let table = kernel();
        let tone = |n: f64| (n * 0.9).sin() as f32;
        let whole: Vec<_> = (0..192).map(|n| [tone(f64::from(n)); 4]).collect();
        let (a, rest) = whole.split_at(64);
        let (b, c) = rest.split_at(64);
        for ratio in [48_000. / 44_100., 1., 0.5] {
            for step in 0..640 {
                let pos = f64::from(step) * 0.1;
                let joined = resample([a, b, c], pos, ratio, &table)[0];
                let reference = resample([&[], &whole, &[]], 64. + pos, ratio, &table)[0];
                assert!((joined - reference).abs() < 1e-6, "{ratio} {pos}");
                if ratio >= 1. {
                    assert!((joined - tone(64. + pos)).abs() < 2e-3, "{ratio} {pos}");
                }
            }
        }
        let chunk = |time, frames: &[[f32; 4]]| Prepared {
            time,
            rate: 48_000.,
            center: false,
            frames: frames.to_vec(),
        };
        // At 1.5x a 64-frame packet spans 2 ms of media time.
        assert!(chunk(1., a).joins(&chunk(1.002, b), 1.5));
        assert!(!chunk(1., a).joins(&chunk(1.004, b), 1.5));
    }
    #[test]
    fn boost_amplifies_quiet_audio_and_compresses_peaks() {
        assert_eq!(apply_volume(0.25, 0.5), 0.125);
        assert_eq!(apply_volume(0.25, 1.0), 0.25);
        assert_eq!(apply_volume(0.25, 1.5), 0.375);
        assert_eq!(apply_volume(-0.25, MAX_VOLUME), -0.5);
        let peak = apply_volume(0.9, MAX_VOLUME);
        assert!((0.9..1.0).contains(&peak));
        assert_eq!(apply_volume(-0.9, MAX_VOLUME), -peak);
    }

    #[test]
    fn prearmed_audio_cut_uses_the_first_sample_at_b_and_preserves_fractional_time() {
        let clock = Clock {
            rate: 1.25,
            epoch: 10,
            cut: Some(PlaybackCut {
                start: 0.45,
                end: 1.14,
                epoch: 11,
            }),
            ..Clock::default()
        };
        let sample = clock.rate / 48_000.0;
        assert_eq!(clock.audio_position(1.14 - sample), (1.14 - sample, 10));
        assert_eq!(clock.audio_position(1.14), (0.45, 11));
        let (wrapped, epoch) = clock.audio_position(1.14 + sample);
        assert_eq!(epoch, 11);
        assert!((wrapped - 0.45 - sample).abs() < 1e-12);
    }
}
