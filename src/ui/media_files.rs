use super::{
    App, Arc, Captions, DecodeMode, Instant, LIBRARY_RETRY, Learning, Library, LocalFile,
    MEDIA_EXTENSIONS, MouseSettings, PathBuf, PendingPicker, Picker, PlaybackSettings, QueueItem,
    Result, Sidebar, SubtitleChoice, Tab, egui, is_caption, library, mpsc, preview, readable_file,
    storyboard,
};
impl App {
    pub(super) fn restore_initial_media(&mut self, ctx: &egui::Context) {
        let Some(startup) = self.library.library_startup.take() else {
            return;
        };
        if startup.mode != DecodeMode::Auto {
            self.media.decoder.mode = startup.mode;
        }
        self.apply_decoder();
        if let Some(path) = startup.path {
            self.open(ctx, path, startup.position, None, false);
        } else {
            match self.library.sidebar.db.last_video() {
                Ok(Some((path, position))) if readable_file(&path) => {
                    self.open(ctx, path, Some(position), None, true);
                }
                Ok(_) => {}
                Err(err) => self.library.sidebar.error = Some(format!("{err:#}")),
            }
        }
    }

    pub(super) fn load_library(
        ctx: &egui::Context,
    ) -> Result<(Sidebar, MouseSettings, PlaybackSettings, bool)> {
        let (db, error) = Library::open_for_startup()?;
        let mouse = db.mouse_settings()?;
        let playback = db.playback_settings()?;
        let hardware_acceleration = db.hardware_acceleration()?;
        Ok((
            Sidebar::new(ctx.clone(), db, error)?,
            mouse,
            playback,
            hardware_acceleration,
        ))
    }

    pub(super) fn poll_library(&mut self, ctx: &egui::Context) -> bool {
        let Some(startup) = &mut self.library.library_startup else {
            return true;
        };
        if let Some(wait) = startup.retry_at.checked_duration_since(Instant::now()) {
            ctx.request_repaint_after(wait);
            return false;
        }
        match Self::load_library(ctx) {
            Ok((sidebar, mouse, playback, hardware_acceleration)) => {
                self.library.sidebar = sidebar;
                match self.library.sidebar.db.decoder() {
                    Ok(settings) => self.media.decoder = settings,
                    Err(err) => self.library.sidebar.error = Some(err.to_string()),
                }
                self.mouse = mouse;
                self.media
                    .player
                    .restore_volume(playback.volume, playback.muted);
                self.media.player.set_rate(playback.rate);
                self.media.player.set_voice_boost(playback.voice);
                self.playback = playback;
                self.saved_playback = playback;
                self.media.hardware_acceleration = hardware_acceleration;
            }
            Err(err) if Library::is_busy(&err) => {
                startup.retry_at = Instant::now() + LIBRARY_RETRY;
                ctx.request_repaint_after(LIBRARY_RETRY);
                return false;
            }
            Err(err) => self.library.sidebar.error = Some(format!("Temporary library · {err:#}")),
        }
        self.restore_initial_media(ctx);
        true
    }

    pub(super) fn open(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        position: Option<f64>,
        queue: Option<QueueItem>,
        paused: bool,
    ) {
        if is_caption(&path) && self.media.player.has_source() {
            let path = path.canonicalize().unwrap_or(path);
            self.load_subtitle_file(path, true, None);
            return;
        }
        self.finish_overlay_drag();
        self.save_history(false);
        let path = path.canonicalize().unwrap_or(path);
        let position = position.unwrap_or_else(|| {
            self.library.sidebar.db.resume(&path).unwrap_or_else(|err| {
                self.library.sidebar.error = Some(format!("{err:#}"));
                0.0
            })
        });
        self.subtitles.track_translation = None;
        self.subtitles.variants = Default::default();
        self.media.storyboard = None;
        self.media.preview.invalidate(&path);
        self.media.network_file = storyboard::is_network_file(&path);
        self.library.path = Some(path.clone());
        self.media.media_generation = self.media.media_generation.wrapping_add(1);
        self.study.learning = Learning::new(
            self.library
                .sidebar
                .db
                .media_settings(&path)
                .unwrap_or_else(|err| {
                    self.library.sidebar.error = Some(format!("{err:#}"));
                    Default::default()
                }),
        );
        self.subtitles.selected_caption = Captions::Off;
        self.subtitles.requested_caption = None;
        self.subtitles.subtitle_optimization = None;
        self.subtitles.subtitle_editor = None;
        self.study.condense_preroll = false;
        self.subtitles.translator.clear();
        self.media.requested_audio = None;
        self.library.queued = queue;
        self.media.stopped = false;
        self.library.reset_history();
        self.title = library::title(&path);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "{} — RivPlayer",
            self.title
        )));
        self.media.picture = None;
        self.layout.new_file();
        self.media.playback_cue = None;
        self.drag = None;
        self.wheel_seek = None;
        self.menu = None;
        self.video_dialog = None;
        self.last_video_click = None;
        self.last_input = Instant::now();
        let source = Arc::new(LocalFile(path));
        if let Some(optimized) = source.optimized_sidecar() {
            self.study.learning.media.subtitles = SubtitleChoice::Sidecar(Some(optimized));
        }
        self.media.player.open_with_audio(
            source,
            position,
            !paused,
            self.study.learning.media.video,
            self.study.learning.media.audio,
            self.study.learning.media.external_audio.clone(),
        );
        if let SubtitleChoice::Sidecar(Some(path)) = &self.study.learning.media.subtitles
            && readable_file(path)
        {
            self.media.player.load_captions(path);
        }
    }

    pub(super) fn save_history(&mut self, include_cover: bool) {
        if self.library.history_forgotten
            || self.media.player.error.is_some()
            || self.media.player.info.is_none()
        {
            return;
        }
        let Some(path) = &self.library.path else {
            return;
        };
        if !self.library.history_saved
            && self.media.picture.is_none()
            && self
                .media
                .player
                .info
                .as_ref()
                .is_some_and(|info| info.current_video.is_some())
        {
            return;
        }
        let cover = if include_cover && !self.library.history_cover {
            self.library.cover_attempt = Instant::now();
            self.media
                .picture
                .as_ref()
                .and_then(|picture| preview::thumbnail(picture))
                .filter(preview::has_detail)
                .map(|image| preview::encode(&image))
                .or_else(|| self.media.storyboard.as_mut()?.cover())
        } else {
            None
        };
        self.library.history_cover |= cover.is_some();
        self.library.sidebar.save(
            path,
            self.wheel_seek
                .as_ref()
                .map_or_else(|| self.media.player.position(), |seek| seek.target),
            self.media.player.duration(),
            self.wheel_seek.is_none() && self.media.player.ended(),
            cover.as_deref(),
        );
        self.library.history_saved = true;
        self.library.saved_at = Instant::now();
    }

    pub(super) fn load_files(
        &mut self,
        ctx: &egui::Context,
        mut files: Vec<PathBuf>,
        destination: Option<Tab>,
    ) {
        files.retain(|path| path.is_file());
        let Some(first) = files.first().cloned() else {
            return;
        };
        if destination.is_none() && files.len() == 1 {
            self.open(ctx, first, None, None, false);
            return;
        }
        files.retain(|path| !is_caption(path));
        if files.is_empty() {
            return;
        }
        for path in &mut files {
            if let Ok(canonical) = path.canonicalize() {
                *path = canonical;
            }
        }
        if destination == Some(Tab::Favorites) {
            self.library.sidebar.add_favorites(&files);
            return;
        }
        match self.library.sidebar.enqueue(&files) {
            Ok(queue) => {
                if destination.is_none() {
                    self.open(ctx, files.remove(0), None, queue, false);
                }
            }
            Err(err) => self.library.sidebar.error = Some(format!("{err:#}")),
        }
    }

    pub(super) fn picker(&mut self, ctx: &egui::Context, kind: Picker) {
        if self.dialog.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        self.dialog = Some(PendingPicker {
            kind,
            result: rx,
            media_generation: matches!(kind, Picker::Audio | Picker::Captions)
                .then_some(self.media.media_generation),
        });
        rivplayer::worker::foreground("file-picker", move || {
            let dialog = rfd::FileDialog::new();
            let files = match kind {
                Picker::Captions => dialog
                    .set_title("Open subtitles")
                    .add_filter("Subtitles", &["srt", "vtt", "ass", "ssa", "sup", "idx"])
                    .pick_file()
                    .into_iter()
                    .collect(),
                Picker::Audio => dialog
                    .set_title("Open external audio")
                    .add_filter(
                        "Audio",
                        &[
                            "ac3", "eac3", "flac", "m4a", "mka", "mp3", "oga", "ogg", "opus",
                            "mp4", "mkv", "mov", "webm",
                        ],
                    )
                    .add_filter("All files", &["*"])
                    .pick_file()
                    .into_iter()
                    .collect(),
                Picker::Media | Picker::Playlist => dialog
                    .set_title("Open media")
                    .add_filter("Video and audio", MEDIA_EXTENSIONS)
                    .add_filter("All files", &["*"])
                    .pick_files()
                    .unwrap_or_default(),
            };
            let _ = tx.send(files);
            ctx.request_repaint();
        });
    }
}
