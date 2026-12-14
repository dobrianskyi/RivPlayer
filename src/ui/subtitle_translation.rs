use std::{
    collections::VecDeque,
    env,
    io::{self, Read, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use eframe::egui;
use rivplayer::engine::Cue;
use serde_json::{Value, json};

pub(super) const MODEL: &str = "Hy-MT3-7B-Q4_K_M.gguf";
const IO_POLL: Duration = Duration::from_millis(250);
const HEARTBEAT: Duration = Duration::from_secs(5);
const WATCHDOG: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(90);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(75);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Russian,
    English,
    German,
}

impl Language {
    pub const CHOICES: [Self; 3] = [Self::Russian, Self::English, Self::German];

    pub fn name(self) -> &'static str {
        match self {
            Self::Russian => "Russian",
            Self::English => "English",
            Self::German => "German",
        }
    }

    pub fn default_for(text: &str) -> Self {
        let letters = text.chars().filter(|ch| ch.is_alphabetic()).count();
        let cyrillic = text
            .chars()
            .filter(|ch| matches!(ch, '\u{0400}'..='\u{052f}'))
            .count();
        if cyrillic >= 3 || cyrillic > letters / 2 {
            Self::English
        } else {
            Self::Russian
        }
    }
}

pub fn choose(button: egui::Response, source: &str) -> Option<Language> {
    let default = Language::default_for(source);
    let mut choice = button.clicked().then_some(default);
    button
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!(
            "Translate to {} · right-click for languages",
            default.name()
        ))
        .context_menu(|ui| {
            for target in Language::CHOICES
                .into_iter()
                .filter(|&target| super::components::LOCAL.engine(target).is_some())
            {
                if ui
                    .button(format!("Translate to {}", target.name()))
                    .clicked()
                {
                    choice = Some(target);
                    ui.close();
                }
            }
        });
    choice
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Video,
    Sidebar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Mozilla,
    HyMt,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mozilla => "Mozilla",
            Self::HyMt => "Hy-MT",
        }
    }
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Mozilla => "mozilla.en-ru",
            Self::HyMt => "hy-mt.en-ru",
        }
    }
    pub fn other(self) -> Self {
        match self {
            Self::Mozilla => Self::HyMt,
            Self::HyMt => Self::Mozilla,
        }
    }
    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_stem()?.to_str()?.to_ascii_lowercase();
        let stem = name.as_str();
        let (base, rev) = stem.rsplit_once('-').unwrap_or((stem, ""));
        let stem = if !rev.is_empty() && rev.bytes().all(|c| c.is_ascii_digit()) {
            base
        } else {
            stem
        };
        [Self::Mozilla, Self::HyMt]
            .into_iter()
            .find(|e| stem == e.suffix() || stem.ends_with(&format!(".{}", e.suffix())))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Prompt {
    pub engine: Engine,
    pub source: String,
    pub target: Language,
}

impl Prompt {
    fn body(&self) -> Value {
        let instruction = format!(
            "Translate only the following subtitle into {} for a language learner. Stay as close to its words and sentence structure as the target language allows. Preserve negation, repetitions and unfinished phrases. For idioms, use the closest equivalent that preserves the meaning. Return only the translation, without explanations or added details.\n\n{}",
            self.target.name(),
            self.source
        );
        json!({
            "messages": [{"role": "user", "content": instruction}],
            "temperature": 0.2, "top_p": 0.8, "max_tokens": 192, "stream": false
        })
    }
}

type Alternative = (PathBuf, super::cue_variants::CueKey);
struct Request {
    id: u64,
    video: PathBuf,
    prompt: Prompt,
    legacy: Option<String>,
    alternative: Option<Alternative>,
}
pub struct View {
    id: u64,
    pub source: String,
    pub target: Language,
    surface: Surface,
    pub result: Option<Result<String, String>>,
}

impl View {
    pub fn text(&self) -> &str {
        match self.result.as_ref() {
            Some(Ok(text)) | Some(Err(text)) => text,
            None => "Translating…",
        }
    }

    pub fn failed(&self) -> bool {
        matches!(self.result, Some(Err(_)))
    }
}

#[derive(Default)]
pub struct Translator {
    worker: Option<Worker>,
    view: Option<View>,
    serial: u64,
}

impl Translator {
    pub fn request(
        &mut self,
        ctx: &egui::Context,
        video: &Path,
        db: &super::library::Library,
        source: String,
        surface: Surface,
        target: Language,
    ) {
        let Some(engine) = super::components::LOCAL.engine(target) else {
            return;
        };
        self.start(
            ctx,
            video,
            db,
            surface,
            Prompt {
                source,
                target,
                engine,
            },
            None,
        );
    }
    pub(super) fn start(
        &mut self,
        ctx: &egui::Context,
        video: &Path,
        db: &super::library::Library,
        surface: Surface,
        prompt: Prompt,
        alternative: Option<Alternative>,
    ) {
        self.serial = self.serial.wrapping_add(1);
        let id = self.serial;
        self.view = Some(View {
            id,
            source: prompt.source.clone(),
            target: prompt.target,
            surface,
            result: None,
        });
        let legacy = db.legacy_translation(prompt.engine, prompt.target, &prompt.source);
        if let Err(error) = legacy.and_then(|legacy| {
            self.submit(
                ctx,
                Request {
                    id,
                    video: video.into(),
                    prompt,
                    legacy,
                    alternative,
                },
            )
        }) {
            self.view.as_mut().unwrap().result = Some(Err(format!("{error:#}")));
        }
        ctx.request_repaint();
    }

    fn submit(&mut self, ctx: &egui::Context, request: Request) -> Result<()> {
        ensure!(
            request.prompt.source.chars().count() <= 1000,
            "This subtitle is too long to translate"
        );
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.thread.is_finished())
        {
            self.stop();
        }
        if self.worker.is_none() {
            self.worker = Some(Worker::start(ctx.clone())?);
        }
        self.worker
            .as_ref()
            .unwrap()
            .requests
            .send(request)
            .map_err(|_| anyhow::anyhow!("The subtitle translator stopped. Try again."))?;
        Ok(())
    }

    pub fn view(&self, surface: Surface) -> Option<&View> {
        self.view.as_ref().filter(|view| view.surface == surface)
    }

    pub fn clear(&mut self) {
        self.view = None;
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let Some(worker) = &self.worker else {
            return;
        };
        *worker.heartbeat.lock().unwrap() = Some(Instant::now());
        for (id, result) in worker.responses.try_iter() {
            if let Some(view) = self.view.as_mut().filter(|view| view.id == id) {
                view.result = Some(result);
            }
        }
        if worker.thread.is_finished() {
            if let Some(view) = self.view.as_mut().filter(|view| view.result.is_none()) {
                view.result = Some(Err("The subtitle translator stopped. Try again.".into()));
            }
            self.stop();
        } else {
            ctx.request_repaint_after(HEARTBEAT);
        }
    }

    pub fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            *worker.heartbeat.lock().unwrap() = None;
            // Cancellation can race a network filesystem sync. Dropping the
            // handle lets the worker close its server after that write completes.
            if worker.thread.is_finished() {
                let _ = worker.thread.join();
            }
        }
    }
}

impl Drop for Translator {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Worker {
    requests: mpsc::Sender<Request>,
    responses: mpsc::Receiver<(u64, Result<String, String>)>,
    heartbeat: Arc<Mutex<Option<Instant>>>,
    thread: thread::JoinHandle<()>,
}

impl Worker {
    fn start(ctx: egui::Context) -> Result<Self> {
        let (requests, incoming) = mpsc::channel::<Request>();
        let (outgoing, responses) = mpsc::channel();
        let heartbeat = Arc::new(Mutex::new(Some(Instant::now())));
        let alive = heartbeat.clone();
        let thread = thread::Builder::new()
            .name("subtitle-translation".into())
            .spawn(move || {
                rivplayer::source::background_io();
                let running = || {
                    alive
                        .lock()
                        .unwrap()
                        .is_some_and(|last| last.elapsed() < WATCHDOG)
                };
                let mut mozilla = None;
                let mut hy_mt = None;
                let mut tracks = super::cue_variants::TrackCache::default();
                let mut cache = VecDeque::<(Prompt, String)>::new();
                while running() {
                    let mut request = match incoming.recv_timeout(IO_POLL) {
                        Ok(request) => request,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    // Only the most recently selected line needs a reply.
                    if let Some(latest) = incoming.try_iter().last() {
                        request = latest;
                    }
                    let Request {
                        id,
                        video,
                        prompt,
                        legacy,
                        alternative,
                    } = request;
                    let result = (|| -> Result<String> {
                        if let Some(text) = super::translation_files::lookup(
                            &video,
                            legacy,
                            prompt.engine,
                            prompt.target,
                            &prompt.source,
                        )? {
                            return Ok(text);
                        }
                        let result = if let Some(text) = alternative.and_then(|(path, key)| {
                            tracks.exported_translation(&path, prompt.engine, &key)
                        }) {
                            Ok(text)
                        } else if let Some((_, text)) = cache.iter().find(|(key, _)| key == &prompt)
                        {
                            Ok(text.clone())
                        } else {
                            let server = match prompt.engine {
                                Engine::Mozilla => &mut mozilla,
                                Engine::HyMt => &mut hy_mt,
                            };
                            let result = translate(server, &prompt, &running);
                            if let Ok(text) = &result {
                                if cache.len() == 96 {
                                    cache.pop_front();
                                }
                                cache.push_back((prompt.clone(), text.clone()));
                            } else {
                                *server = None;
                            }
                            result
                        };
                        let text = result?;
                        super::translation_files::save(
                            &video,
                            prompt.engine,
                            prompt.target,
                            &prompt.source,
                            &text,
                        )?;
                        Ok(text)
                    })();
                    let _ = outgoing.send((id, result.map_err(|error| format!("{error:#}"))));
                    ctx.request_repaint();
                }
            })
            .context("Starting the subtitle translation worker")?;
        Ok(Self {
            requests,
            responses,
            heartbeat,
            thread,
        })
    }
}

fn translate(
    server: &mut Option<Server>,
    prompt: &Prompt,
    running: &impl Fn() -> bool,
) -> Result<String> {
    ensure!(running(), "Translation stopped");
    if let Some(existing) = server.as_mut()
        && existing.child.try_wait()?.is_some()
    {
        *server = None;
    }
    if server.is_none() {
        *server = Some(Server::start(prompt.engine, running)?);
    }
    let server = server.as_ref().unwrap();
    let (path, payload) = match prompt.engine {
        Engine::Mozilla => (
            "/translate",
            json!({"text":prompt.source,"target":match prompt.target {Language::Russian=>"ru",Language::English=>"en",Language::German=>bail!("Mozilla does not include German")}}),
        ),
        Engine::HyMt => ("/v1/chat/completions", prompt.body()),
    };
    let (status, body) = request(
        &server.socket,
        path,
        Some(&payload.to_string()),
        REQUEST_TIMEOUT,
        running,
    )?;
    let response: Value =
        serde_json::from_slice(&body).context("Reading the translation response")?;
    if status != 200 {
        let message = response["error"]["message"]
            .as_str()
            .unwrap_or("The translator rejected the request");
        bail!("{message}");
    }
    let text = match prompt.engine {
        Engine::Mozilla => &response["text"],
        Engine::HyMt => &response["choices"][0]["message"]["content"],
    }
    .as_str()
    .map(str::trim)
    .filter(|text| !text.is_empty())
    .context("The model returned an empty translation")?;
    ensure!(
        response["choices"][0]["finish_reason"] != "length",
        "The translation was too long"
    );
    Ok(text.to_owned())
}

struct Server {
    child: Child,
    socket: PathBuf,
    _directory: tempfile::TempDir,
}

impl Server {
    fn start(backend: Engine, running: &impl Fn() -> bool) -> Result<Self> {
        let executable = env::current_exe().context("Locating RivPlayer")?;
        let install = executable
            .parent()
            .context("Locating the RivPlayer directory")?;
        let directory = tempfile::Builder::new()
            .prefix("rivplayer-")
            .tempdir_in("/tmp")?;
        let socket = directory.path().join("translate.sock");
        let mut log = tempfile::tempfile()?;
        let mut command = if backend == Engine::Mozilla {
            let directory = install.join("mozilla");
            let mut command = Command::new(directory.join("node"));
            command
                .env_remove("NODE_OPTIONS")
                .env_remove("NODE_PATH")
                .current_dir(&directory)
                .arg(directory.join("server.cjs"))
                .arg(&socket);
            command
        } else {
            let engine = install.join("translator");
            let binary = engine.join("llama-server");
            ensure!(
                binary.is_file(),
                "The RivPlayer bundle is missing the subtitle translator"
            );
            let model = install.join(MODEL);
            ensure!(model.is_file(), "The RivPlayer bundle is missing {MODEL}");

            let mut command = Command::new(binary);
            // Ignore model/server settings from unrelated llama.cpp processes.
            for (name, _) in
                env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("LLAMA_ARG_"))
            {
                command.env_remove(name);
            }
            command
                .current_dir(&engine)
                .env("LD_LIBRARY_PATH", &engine)
                .arg("--model")
                .arg(&model)
                .arg("--host")
                .arg(&socket)
                .args([
                    "--offline",
                    "--no-webui",
                    "--ctx-size",
                    "2048",
                    "--parallel",
                    "1",
                    "--threads",
                    "6",
                    "--n-gpu-layers",
                    "0",
                    "--sleep-idle-seconds",
                    "300",
                    "--log-verbosity",
                    "2",
                ]);
            command
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log.try_clone()?));
        let parent = std::process::id();
        // Also handles crashes and SIGKILL, including the race between fork and prctl.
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
        let child = command
            .spawn()
            .context("Starting the bundled subtitle translator")?;
        let mut server = Self {
            child,
            socket,
            _directory: directory,
        };
        let deadline = Instant::now() + START_TIMEOUT;
        while running() && Instant::now() < deadline {
            if let Some(status) = server.child.try_wait()? {
                use std::io::Seek;
                let mut message = String::new();
                let _ = log.rewind();
                let _ = log.take(8192).read_to_string(&mut message);
                let detail = message
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("Check the portable translator files.");
                bail!("Subtitle translator exited ({status}). {detail}");
            }
            if matches!(
                request(
                    &server.socket,
                    "/health",
                    None,
                    Duration::from_secs(1),
                    running
                ),
                Ok((200, _))
            ) {
                return Ok(server);
            }
            thread::sleep(IO_POLL);
        }
        ensure!(running(), "Translation stopped");
        bail!("The subtitle translation model took too long to load")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn request(
    socket: &Path,
    path: &str,
    payload: Option<&str>,
    timeout: Duration,
    running: &impl Fn() -> bool,
) -> Result<(u16, Vec<u8>)> {
    let mut stream =
        UnixStream::connect(socket).context("Connecting to the subtitle translator")?;
    stream.set_read_timeout(Some(IO_POLL))?;
    stream.set_write_timeout(Some(IO_POLL))?;
    if let Some(payload) = payload {
        write!(
            stream,
            "POST {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        )?;
    } else {
        write!(
            stream,
            "GET {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )?;
    }
    let deadline = Instant::now() + timeout;
    let mut response = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        ensure!(running(), "Translation stopped");
        ensure!(
            Instant::now() < deadline,
            "The subtitle translator took too long to respond"
        );
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                response.extend_from_slice(&buffer[..n]);
                ensure!(
                    response.len() <= 128 * 1024,
                    "The translation response is too large"
                );
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(error).context("Reading from the subtitle translator"),
        }
    }
    let end = response
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .context("Invalid subtitle translator response")?;
    let header = std::str::from_utf8(&response[..end])?;
    let code = header
        .split_ascii_whitespace()
        .nth(1)
        .context("Missing translator response status")?
        .parse()?;
    Ok((code, response.split_off(end + 4)))
}

enum CheckpointOp {
    Append(usize, Cue),
    Finish(PathBuf),
    Sync,
}
enum Saved {
    Cue(Cue),
    Finished(PathBuf),
}

pub struct TrackTranslation {
    pub engine: Engine,
    cues: Vec<Cue>,
    pub display: Vec<Cue>,
    done: usize,
    writes: mpsc::Sender<(CheckpointOp, Option<egui::Context>)>,
    saved: mpsc::Receiver<Result<Saved>>,
    writing: bool,
    pub paused: bool,
    translator: Translator,
    pub original: super::preferences::OriginalSubtitles,
}

impl TrackTranslation {
    pub fn new(
        video: &Path,
        cues: &[Cue],
        original: super::preferences::OriginalSubtitles,
        engine: Engine,
    ) -> Result<Self> {
        let (mut checkpoint, saved) =
            super::translation_checkpoint::Checkpoint::open(video, cues, engine)?;
        let done = saved.len();
        let mut display = saved;
        display.extend_from_slice(&cues[done..]);
        let (writes, requests) = mpsc::channel::<(CheckpointOp, Option<egui::Context>)>();
        let (responses, saved) = mpsc::channel();
        thread::Builder::new()
            .name("translation-checkpoint".into())
            .spawn(move || {
                rivplayer::source::background_io();
                for (command, ctx) in requests {
                    let result = match command {
                        CheckpointOp::Append(index, cue) => {
                            checkpoint.append(index, &cue).map(|()| Saved::Cue(cue))
                        }
                        CheckpointOp::Finish(path) => checkpoint.finish(&path).map(Saved::Finished),
                        CheckpointOp::Sync => {
                            if let Err(e) = checkpoint.sync() {
                                eprintln!("Checkpoint sync: {e}");
                            }
                            continue;
                        }
                    };
                    if responses.send(result).is_err() {
                        break;
                    }
                    if let Some(ctx) = ctx {
                        ctx.request_repaint();
                    }
                }
                let _ = checkpoint.sync();
            })?;
        Ok(Self {
            engine,
            cues: cues.to_vec(),
            display,
            done,
            writes,
            saved,
            writing: false,
            paused: false,
            translator: Translator::default(),
            original,
        })
    }

    pub fn show_generated_track(&self) -> bool {
        match &self.original {
            super::preferences::OriginalSubtitles::Sidecar(path) => {
                Engine::from_path(path).is_none_or(|source| source == self.engine)
            }
            super::preferences::OriginalSubtitles::Embedded(_) => true,
        }
    }

    pub fn translated_engine(&self, index: usize) -> Option<Engine> {
        if index < self.done {
            Some(self.engine)
        } else if let super::preferences::OriginalSubtitles::Sidecar(path) = &self.original {
            Engine::from_path(path)
        } else {
            None
        }
    }

    pub fn progress(&self) -> String {
        if self.paused {
            format!("Resume translation · {}/{}", self.done, self.cues.len())
        } else {
            format!("Pause translation · {}/{}", self.done, self.cues.len())
        }
    }

    pub fn pause(&mut self) {
        self.paused = true;
        let _ = self.writes.send((CheckpointOp::Sync, None));
        self.translator = Translator::default();
    }

    pub fn poll(
        &mut self,
        ctx: &egui::Context,
        video: &Path,
        db: &super::library::Library,
    ) -> Result<Option<PathBuf>> {
        if self.writing {
            let result = match self.saved.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(_) => bail!("Checkpoint worker stopped"),
            };
            self.writing = false;
            match result? {
                Saved::Cue(cue) => {
                    self.display[self.done] = cue;
                    self.done += 1;
                    ctx.request_repaint();
                    return Ok(None);
                }
                Saved::Finished(path) => return Ok(Some(path)),
            }
        }
        if self.paused {
            return Ok(None);
        }
        self.translator.poll(ctx);
        let index = self.done;
        let Some(cue) = self.cues.get(index) else {
            self.writes
                .send((CheckpointOp::Finish(video.into()), Some(ctx.clone())))?;
            self.writing = true;
            return Ok(None);
        };
        let (mut en, mut ru) = super::study::lines(&cue.text);
        let target = if en.is_empty() {
            Language::English
        } else {
            Language::Russian
        };
        let source = if en.is_empty() { &ru } else { &en };
        let value = if let Some(view) = self.translator.view(Surface::Video) {
            match &view.result {
                None => return Ok(None),
                Some(Err(error)) => bail!("Subtitle {} · {error}", index + 1),
                Some(Ok(text)) => text.split_whitespace().collect::<Vec<_>>().join(" "),
            }
        } else {
            self.translator.start(
                ctx,
                video,
                db,
                Surface::Video,
                Prompt {
                    source: source.clone(),
                    target,
                    engine: self.engine,
                },
                None,
            );
            return Ok(None);
        };
        if en.is_empty() {
            en = value;
        } else {
            ru = value;
        }
        let translated = Cue {
            start: cue.start,
            end: cue.end,
            text: format!("{en}\n{ru}"),
        };
        self.writes
            .send((CheckpointOp::Append(index, translated), Some(ctx.clone())))?;
        self.writing = true;
        self.translator.clear();
        ctx.request_repaint();
        Ok(None)
    }
}

#[cfg(test)]
mod track_tests {
    use super::*;
    use crate::ui::{library::Library, preferences::OriginalSubtitles};

    #[test]
    fn background_translation_resumes_without_replacing_mozilla() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let video = temp.path().join("sample.mp4");
        std::fs::File::create(&video)?;
        let original = OriginalSubtitles::Sidecar(video.with_extension("mozilla.en-ru.srt"));
        let cues = [
            Cue {
                start: 1.,
                end: 2.,
                text: "First.\nПервый.".into(),
            },
            Cue {
                start: 2.,
                end: 3.,
                text: "Second.\nВторой.".into(),
            },
        ];
        let ctx = egui::Context::default();
        let db = Library::temporary()?;
        for (en, ru) in [("First.", "Первое."), ("Second.", "Второе.")] {
            super::super::translation_files::save(&video, Engine::HyMt, Language::Russian, en, ru)?;
        }
        let open = || TrackTranslation::new(&video, &cues, original.clone(), Engine::HyMt);
        let mut job = open()?;
        assert!(!job.show_generated_track());
        let start = Instant::now();
        while job.done == 0 {
            ensure!(start.elapsed().as_secs() < 5);
            job.poll(&ctx, &video, &db)?;
            thread::yield_now();
        }
        drop(job);

        let mut resumed = loop {
            match open() {
                Ok(job) => break job,
                Err(e) if start.elapsed().as_secs() >= 5 => return Err(e),
                Err(_) => thread::yield_now(),
            }
        };
        assert_eq!(resumed.done, 1);
        assert!(!resumed.show_generated_track());
        let path = loop {
            ensure!(start.elapsed().as_secs() < 5);
            if let Some(path) = resumed.poll(&ctx, &video, &db)? {
                break path;
            }
            thread::yield_now();
        };
        assert!(!resumed.show_generated_track());
        let saved = rivplayer::engine::read_sidecar(&path)?;
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].text, "First.\nПервое.");
        assert_eq!(saved[1].text, "Second.\nВторое.");
        Ok(())
    }
}
