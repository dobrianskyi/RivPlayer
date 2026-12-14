use std::{
    env,
    fs::File,
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, Receiver},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use eframe::egui;
use rivplayer::{
    engine::{self, AudioChunk, Event, Options},
    source::{LocalFile, MediaSource},
};
use rustix::{
    fs::{CWD, OFlags, RenameFlags, fcntl_getfl, fcntl_setfl, renameat_with},
    pty::{OpenptFlags, ioctl_tiocgptpeer, openpt, unlockpt},
};

#[derive(Clone, Copy)]
pub enum Model {
    GigaAm,
    ParakeetEnglish,
    ParakeetUltra,
}

impl Model {
    pub(super) fn file(self) -> &'static str {
        match self {
            Self::GigaAm => "gigaam-v3-e2e-rnnt-Q8_0.gguf",
            Self::ParakeetEnglish => "parakeet-tdt-0.6b-v2-Q8_0.gguf",
            Self::ParakeetUltra => "parakeet-ultra-Q8_0.gguf",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Track {
    pub video: Option<u32>,
    pub audio: Option<u32>,
    pub external_audio: Option<PathBuf>,
}

#[derive(Clone, Copy)]
pub enum Progress {
    Audio(Option<u8>),
    Speech(u8),
}

pub enum Update {
    Progress(Progress),
    Finished(Result<Option<PathBuf>>),
}

pub struct Job {
    pub track: Track,
    pub media_generation: u64,
    pub updates: Receiver<Update>,
    pub progress: Progress,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Job {
    pub fn start(
        path: PathBuf,
        track: Track,
        model: Model,
        media_generation: u64,
        ctx: egui::Context,
    ) -> Result<Self> {
        let (send, updates) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let worker_track = track.clone();
        let worker = thread::Builder::new()
            .name("subtitle-generation".into())
            .spawn(move || {
                rivplayer::source::background_io();
                let update = |event| {
                    let _ = send.send(event);
                    ctx.request_repaint();
                };
                let result = generate(&path, &worker_track, model, &worker_cancel, |progress| {
                    update(Update::Progress(progress));
                });
                update(Update::Finished(result));
            })
            .context("Starting subtitle generation")?;
        Ok(Self {
            track,
            media_generation,
            updates,
            progress: Progress::Audio(None),
            cancel,
            worker: Some(worker),
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }

    pub fn cancelling(&self) -> bool {
        self.cancel.load(Relaxed)
    }

    pub fn stop(mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn generate(
    path: &Path,
    track: &Track,
    model: Model,
    cancel: &AtomicBool,
    progress: impl Fn(Progress),
) -> Result<Option<PathBuf>> {
    let executable = env::current_exe().context("Locating the RivPlayer installation")?;
    let directory = executable
        .parent()
        .context("Locating the RivPlayer directory")?;
    let wavo = directory.join("wavo");
    ensure!(wavo.is_file(), "The RivPlayer bundle is missing wavo");
    let model = model.file();
    ensure!(
        directory.join(model).is_file(),
        "The RivPlayer bundle is missing {model}"
    );

    let mut audio = tempfile::tempfile().context("Creating temporary audio")?;
    write_audio(path, track, cancel, &mut audio, &progress)?;
    if cancel.load(Relaxed) {
        return Ok(None);
    }

    let output = tempfile::Builder::new()
        .suffix(".srt")
        .tempfile_in(path.parent().context("Locating the video directory")?)
        .context("Creating subtitles alongside the video")?;
    let (mut log, stderr) = RecognitionLog::new().context("Opening the recognition log")?;
    progress(Progress::Speech(0));
    let mut command = Command::new(wavo);
    command
        .current_dir(directory)
        .args(["run", model, "/proc/self/fd/0", "--srt"])
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .stdin(Stdio::from(audio))
        .stdout(Stdio::from(output.as_file().try_clone()?))
        .stderr(stderr);
    let parent = std::process::id();
    // The worker normally reaps the process. Stop it on application exit as well.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
    let mut child = command.spawn().context("Starting the bundled wavo")?;
    drop(command);
    let status = loop {
        if cancel.load(Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        log.update(&progress);
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(75)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err).context("Waiting for wavo");
            }
        }
    };
    if !status.success() {
        log.update(&progress);
        let message = log.diagnostics();
        bail!(
            "wavo failed ({status}){}",
            message.map_or(String::new(), |s| format!(" · {s}"))
        );
    }
    ensure!(
        output.as_file().metadata()?.len() != 0,
        "No speech found in the selected audio track"
    );
    engine::read_sidecar(output.path()).context("Reading generated subtitles")?;
    if cancel.load(Relaxed) {
        return Ok(None);
    }
    publish(output, path).map(Some)
}

struct RecognitionLog {
    reader: File,
    terminal: bool,
    tail: Vec<u8>,
    percent: u8,
}

impl RecognitionLog {
    fn new() -> io::Result<(Self, Stdio)> {
        let flags = OpenptFlags::RDWR | OpenptFlags::CLOEXEC | OpenptFlags::NOCTTY;
        let terminal = || -> io::Result<(File, File)> {
            let master = openpt(flags)?;
            unlockpt(&master)?;
            fcntl_setfl(&master, fcntl_getfl(&master)? | OFlags::NONBLOCK)?;
            let slave = ioctl_tiocgptpeer(&master, flags)?;
            Ok((File::from(master), File::from(slave)))
        };
        let (reader, writer, terminal) = match terminal() {
            Ok((master, slave)) => (master, slave, true),
            Err(_) => {
                let file = tempfile::tempfile()?;
                (file.try_clone()?, file, false)
            }
        };
        Ok((
            Self {
                reader,
                terminal,
                tail: Vec::new(),
                percent: 0,
            },
            Stdio::from(writer),
        ))
    }

    fn update(&mut self, report: &impl Fn(Progress)) {
        if !self.terminal {
            return;
        }
        let mut buffer = [0; 4096];
        for _ in 0..4 {
            let Ok(length) = self.reader.read(&mut buffer) else {
                break;
            };
            if length == 0 {
                break;
            }
            self.tail.extend_from_slice(&buffer[..length]);
            self.tail
                .drain(..self.tail.len().saturating_sub(buffer.len()));
        }
        if let Some(percent) = recognition_percent(&String::from_utf8_lossy(&self.tail))
            && percent > self.percent
        {
            self.percent = percent;
            report(Progress::Speech(percent));
        }
    }

    fn diagnostics(&mut self) -> Option<String> {
        if !self.terminal {
            let start = self.reader.metadata().ok()?.len().saturating_sub(2048);
            self.reader.seek(SeekFrom::Start(start)).ok()?;
            (&mut self.reader)
                .take(2048)
                .read_to_end(&mut self.tail)
                .ok()?;
        }
        String::from_utf8_lossy(&self.tail)
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.chars().any(char::is_control))
            .map(str::to_owned)
    }
}

fn recognition_percent(log: &str) -> Option<u8> {
    // The bundled wavo CLI shows the current chunk, so only count earlier chunks.
    log.rsplit("transcribing ").find_map(|text| {
        let (current, total) = text.split_once(' ')?.0.split_once('/')?;
        let current = current.parse::<u64>().ok()?;
        let total = total.parse::<u64>().ok()?;
        (current > 0 && current <= total).then(|| ((current - 1).saturating_mul(100) / total) as u8)
    })
}

fn publish(output: tempfile::NamedTempFile, path: &Path) -> Result<PathBuf> {
    let canonical = path.with_extension("srt");
    let mut output = match output.persist_noclobber(&canonical) {
        Ok(_) => return Ok(canonical),
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => err.file,
        Err(err) => return Err(err.error).context("Saving generated subtitles"),
    };
    for n in 1.. {
        let version = path.with_extension(format!("{n}.srt"));
        match output.persist_noclobber(&version) {
            Ok(_) => {
                // The completed output and the previous SRT exchange names atomically.
                let can_exchange = std::fs::symlink_metadata(&canonical)
                    .is_ok_and(|file| file.is_file() || file.is_symlink());
                if can_exchange
                    && renameat_with(CWD, &version, CWD, &canonical, RenameFlags::EXCHANGE).is_ok()
                {
                    return Ok(canonical);
                }
                return Ok(version);
            }
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => output = err.file,
            Err(err) => {
                return Err(err.error)
                    .with_context(|| format!("Saving subtitles to {}", version.display()));
            }
        }
    }
    unreachable!("The subtitle filename iterator is unbounded")
}

fn write_audio(
    path: &Path,
    track: &Track,
    cancel: &AtomicBool,
    file: &mut File,
    report: &impl Fn(Progress),
) -> Result<()> {
    let mut wav = Wav::new(file)?;
    let external = track.external_audio.clone().map(LocalFile);
    let options = Options {
        video: track.video,
        audio: track.audio,
        ..Options::default()
    };
    let mut error = None;
    let mut duration = None;
    let mut percent = None;
    engine::decode_audio(
        &LocalFile(path.to_owned()),
        external.as_ref().map(|source| source as &dyn MediaSource),
        options,
        cancel,
        |event| {
            error = match event {
                Event::Info(info) => {
                    duration = info.duration.filter(|duration| duration.is_finite());
                    if duration.is_some() {
                        percent = Some(0);
                        report(Progress::Audio(percent));
                    }
                    None
                }
                Event::Audio(chunk) => wav
                    .write(&chunk)
                    .map(|()| {
                        let next = duration.map(|duration| {
                            (chunk.end() / duration * 100.0).clamp(0.0, 100.0) as u8
                        });
                        if next > percent {
                            percent = next;
                            report(Progress::Audio(percent));
                        }
                    })
                    .err(),
                Event::Notice(message)
                    if message.starts_with("Audio unavailable:")
                        || message.starts_with("External audio:") =>
                {
                    Some(anyhow::anyhow!(message))
                }
                _ => None,
            };
            error.is_none()
        },
    )?;
    if let Some(err) = error {
        return Err(err).context("Preparing the audio track");
    }
    if !cancel.load(Relaxed) {
        wav.finish()?;
    }
    Ok(())
}

struct Wav<'a> {
    file: BufWriter<&'a mut File>,
    rate: u32,
    frames: u64,
    buffer: Vec<u8>,
}

impl<'a> Wav<'a> {
    fn new(file: &'a mut File) -> Result<Self> {
        let mut file = BufWriter::new(file);
        file.write_all(&[0; 44])?;
        Ok(Self {
            file,
            rate: 0,
            frames: 0,
            buffer: Vec::new(),
        })
    }

    fn write(&mut self, chunk: &AudioChunk) -> Result<()> {
        let samples = &chunk.samples;
        if self.rate == 0 {
            self.rate = samples.rate;
            ensure!(
                (1_000..=384_000).contains(&self.rate),
                "Unsupported sample rate"
            );
        }
        let count = samples.data.len() / samples.channels;
        let start = (chunk.time * f64::from(self.rate)).round() as u64;
        let length = (count as f64 * f64::from(self.rate) / f64::from(samples.rate)).round() as u64;
        let end = start.saturating_add(length);
        ensure!(
            end <= u64::from((u32::MAX - 36) / 2),
            "The audio track is too large for WAV"
        );
        if end <= self.frames {
            return Ok(());
        }
        if start > self.frames {
            // Preserve stream gaps and initial audio delays on the video timeline.
            self.file.seek(SeekFrom::Start(44 + start * 2))?;
        }
        self.buffer.clear();
        for pos in start.max(self.frames)..end {
            let offset = ((pos - start) * u64::from(samples.rate) / u64::from(self.rate)) as usize;
            let index = offset.min(count - 1) * samples.channels;
            let frame = &samples.data[index..index + samples.channels];
            let mean = frame.iter().sum::<f32>() / frame.len() as f32;
            let mono = samples
                .layout
                .center
                .and_then(|center| frame.get(center))
                .map_or(mean, |&center| (mean + center) * 0.5);
            let pcm = (mono.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            self.buffer.extend_from_slice(&pcm.to_le_bytes());
        }
        self.file.write_all(&self.buffer)?;
        self.frames = end;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        ensure!(self.frames != 0, "No audio samples in the selected track");
        let bytes = (self.frames * 2) as u32;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(b"RIFF")?;
        self.file.write_all(&(36 + bytes).to_le_bytes())?;
        self.file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
        self.file.write_all(&self.rate.to_le_bytes())?;
        self.file.write_all(&(self.rate * 2).to_le_bytes())?;
        self.file.write_all(b"\x02\0\x10\0data")?;
        self.file.write_all(&bytes.to_le_bytes())?;
        self.file.seek(SeekFrom::Start(0))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognition_progress_counts_only_completed_chunks() {
        assert_eq!(recognition_percent("transcribing 1s"), None);
        assert_eq!(
            recognition_percent("\x1b[2K⠂ transcribing 2/7 1s"),
            Some(14)
        );
        assert_eq!(
            recognition_percent("transcribing 7/7 2s\r\x1b[2K"),
            Some(85)
        );
        assert_eq!(recognition_percent("transcribing 2/1"), None);
    }

    #[test]
    fn saving_generated_subtitles_keeps_the_previous_versions() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let video = directory.path().join("video.mkv");
        let original = video.with_extension("srt");
        let first = video.with_extension("1.srt");
        std::fs::write(&original, "existing subtitles")?;
        std::fs::write(&first, "earlier subtitles")?;
        let mut output = tempfile::NamedTempFile::new_in(directory.path())?;
        output.write_all(b"new subtitles")?;
        assert_eq!(publish(output, &video)?, original);
        assert_eq!(std::fs::read_to_string(&original)?, "new subtitles");
        assert_eq!(std::fs::read_to_string(&first)?, "earlier subtitles");
        assert_eq!(
            std::fs::read_to_string(video.with_extension("2.srt"))?,
            "existing subtitles"
        );
        Ok(())
    }
}
