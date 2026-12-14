mod captions_view;
mod chrome;
mod media_files;
mod menu;
use captions_view::{BitmapOverlay, caption_bottom};
use chrome::wheel_step;
use menu::Menu;
mod components;
mod controls;
mod cue_variants;
mod dialogs;
mod dictionary;
mod file_manager;
mod frequency;
mod layout;
mod learning;
mod library;
mod library_rows;
mod mpris;
mod overlays;
mod preferences;
mod preview;
mod sidebar;
mod storyboard;
mod study;
mod subtitle_editor;
mod subtitle_generation;
mod subtitle_optimization;
mod subtitle_translation;
mod translation_checkpoint;
mod translation_files;
mod video;

use std::{
    env,
    fs::{self, File},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Key, Pos2,
    Rect, RichText, Sense, Vec2, pos2, vec2,
};
use eframe::glow::{self, HasContext as _};
use rivplayer::{
    engine::{
        BitmapFrame, Captions, DecodeMode, FORWARD_SKIP_LEAD, MAX_VOLUME, Options, Picture, Player,
        Repeat, Track, active_cue,
    },
    source::{LocalFile, is_caption},
};

use preview::Preview;
use sidebar::{Action, QueueItem, Sidebar};

use controls::{
    Icon, PANEL_BACKGROUND, PANEL_BORDER, PlaybackCue, RED, WHITE, button, draw, gradient,
    named_button, seekbar, timestamp, volume_slider,
};
use layout::Layout;
use learning::{Command as Learn, CondensedPosition, Learning};
use library::Library;
use overlays::{Clock, Drag as OverlayDrag, TimeAction};
use preferences::{
    ClickAction, MouseSettings, OriginalSubtitles, PlaybackSettings, SubtitleChoice, Tab,
};
use subtitle_optimization::State as SubtitleOptimization;
use subtitle_translation::{
    Engine as TranslationEngine, Surface as TranslationSurface, Translator,
};

const SEEK_OFFSET: f32 = 59.0;
const VOLUME_STEP: f32 = 5.0;
const WHEEL_SETTLE: Duration = Duration::from_millis(12);
const WHEEL_MAX_WAIT: Duration = Duration::from_millis(45);
const LIBRARY_RETRY: Duration = Duration::from_millis(160);
const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "m4a", "mkv", "mka", "webm", "mov", "avi", "ts", "m2ts", "mts", "mpg", "mpeg",
    "vob", "flv", "ogg", "oga", "ogv", "opus", "3gp", "mp3", "flac", "ac3", "eac3",
];

pub fn launch(path: Option<PathBuf>, mut options: Options, position_explicit: bool) -> Result<()> {
    let hardware_acceleration = Library::startup_hardware_acceleration().unwrap_or_else(|err| {
        log::warn!(
            "Unable to read the hardware acceleration setting. Using software rendering. {err:#}"
        );
        false
    });
    let software_rendering = !hardware_acceleration;
    if software_rendering {
        // Set the OpenGL driver environment before winit or EGL/GLX initializes.
        let mut variables = vec![
            ("LIBGL_ALWAYS_SOFTWARE", "true"),
            ("GALLIUM_DRIVER", "llvmpipe"),
            ("__GLX_VENDOR_LIBRARY_NAME", "mesa"),
        ];
        if let Some(mesa) = [
            "/etc/glvnd/egl_vendor.d/50_mesa.json",
            "/usr/share/glvnd/egl_vendor.d/50_mesa.json",
        ]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        {
            variables.push(("__EGL_VENDOR_LIBRARY_FILENAMES", mesa));
        }
        if variables
            .iter()
            .any(|(key, value)| env::var(key).as_deref() != Ok(*value))
        {
            let err = Command::new(env::current_exe()?)
                .args(env::args_os().skip(1))
                .envs(variables)
                .exec();
            return Err(err).context("Starting RivPlayer with software graphics");
        }
        options.mode = DecodeMode::Software;
    }
    let icon = Arc::new(
        eframe::icon_data::from_png_bytes(include_bytes!("../../assets/rivplayer.png"))
            .context("Loading the RivPlayer icon")?,
    );
    let mut native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RivPlayer")
            .with_app_id("rivplayer")
            .with_icon(icon.clone())
            .with_inner_size(layout::INITIAL_SIZE)
            .with_min_inner_size(layout::MIN_VIDEO),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    match std::env::var("RIVPLAYER_WAYLAND").as_deref() {
        Ok("0") => {
            use winit::platform::x11::EventLoopBuilderExtX11;
            native.event_loop_builder = Some(Box::new(|builder| {
                builder.with_x11();
            }));
        }
        Ok("1") => {
            use winit::platform::wayland::EventLoopBuilderExtWayland;
            native.event_loop_builder = Some(Box::new(|builder| {
                builder.with_wayland();
            }));
        }
        _ => {}
    }
    eframe::run_native(
        "RivPlayer",
        native,
        Box::new(move |cc| {
            Ok(Box::new(App::new(
                cc,
                path,
                options,
                position_explicit,
                software_rendering,
                &icon,
            )?))
        }),
    )
    .map_err(|err| anyhow!("Opening RivPlayer: {err}"))
}

#[derive(Clone, Copy)]
enum Picker {
    Media,
    Captions,
    Audio,
    Playlist,
}

struct PendingPicker {
    kind: Picker,
    result: Receiver<Vec<PathBuf>>,
    media_generation: Option<u64>,
}

struct CaptionRequest {
    path: PathBuf,
    show_on_video: bool,
    original: Option<OriginalSubtitles>,
}

struct LibraryStartup {
    mode: DecodeMode,
    path: Option<PathBuf>,
    position: Option<f64>,
    retry_at: Instant,
}

struct WheelSeek {
    target: f64,
    started: Instant,
    due: Instant,
}

fn data_home() -> Result<PathBuf> {
    rivplayer::files::xdg_dir("XDG_DATA_HOME", ".local/share")
        .context("Local data directory is unavailable")
}

/// Ends a helper process together with the player, including after a crash
/// or SIGKILL, and covers the race between fork and prctl.
fn stop_with_parent(command: &mut Command) {
    let parent = std::process::id();
    // SAFETY: the hook only calls async-signal-safe functions after fork.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}
struct PlayerState {
    show_stats: bool,
    decoder: library::DecoderSettings,
    nodes: Vec<u16>,
    player: Player,
    media_controls: mpris::MediaControls,
    mpris_seeked: bool,
    stopped: bool,
    hardware_acceleration: bool,
    software_rendering: bool,
    requested_audio: Option<PathBuf>,
    renderer: Arc<Mutex<video::Renderer>>,
    picture: Option<Arc<Picture>>,
    serial: u64,
    media_generation: u64,
    playback_cue: Option<PlaybackCue>,
    preview: Preview,
    storyboard: Option<storyboard::Storyboard>,
    network_file: bool,
}
struct SubtitleState {
    selected_caption: Captions,
    requested_caption: Option<CaptionRequest>,
    subtitle_editor: Option<subtitle_editor::Editor>,
    translator: Translator,
    variants: cue_variants::Variants,
    track_translation: Option<subtitle_translation::TrackTranslation>,
    subtitle_job: Option<subtitle_generation::Job>,
    subtitle_optimization: Option<SubtitleOptimization>,
    bitmap_captions: Option<BitmapOverlay>,
    caption_drag: OverlayDrag,
}
struct StudyState {
    condense_preroll: bool,
    learning: Learning,
    caption_words: study::CaptionWords,
    frequency_report: Option<[usize; 6]>,
}
struct LibraryState {
    sidebar: Sidebar,
    library_startup: Option<LibraryStartup>,
    path: Option<PathBuf>,
    queued: Option<QueueItem>,
    saved_at: Instant,
    history_saved: bool,
    history_forgotten: bool,
    history_cover: bool,
    cover_attempt: Instant,
}
impl PlayerState {
    fn picture_aspect(&self) -> Option<f32> {
        let picture = self.picture.as_ref()?;
        let sample_aspect = self
            .player
            .info
            .as_ref()
            .and_then(|info| {
                info.video
                    .iter()
                    .find(|track| Some(track.index) == info.current_video)
            })
            .map_or(1.0, |track| track.pixel_aspect);
        let aspect = picture.width as f32 * sample_aspect / picture.height as f32;
        (aspect.is_finite() && aspect > 0.0).then_some(aspect)
    }
}
impl SubtitleState {
    fn subtitle_work_pending(&self) -> bool {
        self.track_translation.is_some()
            || self.subtitle_job.is_some()
            || self.optimization_in_progress()
    }

    fn optimization_in_progress(&self) -> bool {
        self.subtitle_optimization
            .as_ref()
            .is_some_and(SubtitleOptimization::in_progress)
    }
}
impl LibraryState {
    fn reset_history(&mut self) {
        self.history_saved = false;
        self.history_forgotten = false;
        self.history_cover = false;
        self.cover_attempt = Instant::now();
    }
}
struct App {
    media: PlayerState,
    subtitles: SubtitleState,
    study: StudyState,
    library: LibraryState,
    playback: PlaybackSettings,
    saved_playback: PlaybackSettings,
    clock: Clock,
    clock_drag: OverlayDrag,
    title: String,
    title_icon: egui::TextureHandle,
    last_input: Instant,
    pointer: Option<Pos2>,
    fullscreen: bool,
    menu: Option<Menu>,
    drag: Option<f64>,
    wheel_seek: Option<WheelSeek>,
    volume_open: bool,
    dialog: Option<PendingPicker>,
    video_dialog: Option<dialogs::Dialog>,
    mouse: MouseSettings,
    last_video_click: Option<ClickAction>,
    layout: Layout,
}

impl App {
    fn show_sidebar(&mut self, ui: &mut egui::Ui, panel: Rect, ctx: &egui::Context) {
        let mut drop_hovered = false;
        if self.library.sidebar.drop_tab().is_some()
            && ui.input(|input| !input.raw.hovered_files.is_empty())
        {
            drop_hovered = self
                .layout
                .pointer(ctx)
                .is_some_and(|point| panel.contains(point));
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        let can_edit_captions =
            !self.subtitles.subtitle_work_pending() && !self.media.player.captions_loading();
        if let Some(action) = self.library.sidebar.show(
            ui,
            panel,
            self.library
                .path
                .as_deref()
                .map(|path| (path, self.library.queued)),
            self.playback.time,
            drop_hovered,
            |ui| {
                self.study.learning.show(
                    ui,
                    &self.media.player,
                    (
                        self.subtitles.selected_caption,
                        self.subtitles
                            .track_translation
                            .as_ref()
                            .filter(|job| job.show_generated_track())
                            .map(|job| job.display.as_slice()),
                    ),
                    self.playback.follow,
                    can_edit_captions,
                    (self.playback.translation_enabled
                        && components::LOCAL
                            .engine(subtitle_translation::Language::Russian)
                            .is_some())
                    .then_some(&self.subtitles.translator),
                )
            },
        ) {
            match action {
                Action::Open(path, queue) => self.open(ctx, path, None, queue, false),
                Action::AddFiles => self.picker(ctx, Picker::Playlist),
                Action::Forget(path) if self.library.path.as_ref() == Some(&path) => {
                    self.library.history_forgotten = true
                }
                Action::Forget(_) => {}
                Action::ForgetAll => self.library.history_forgotten = true,
                Action::Subtitle(command) => self.learning_action(ctx, command),
                Action::Time(action) => self.time_action(ctx, action),
            }
        }
    }

    fn new(
        cc: &eframe::CreationContext<'_>,
        path: Option<PathBuf>,
        options: Options,
        position_explicit: bool,
        software_rendering: bool,
        icon: &egui::IconData,
    ) -> Result<Self> {
        let gl = cc
            .gl
            .as_ref()
            .ok_or_else(|| anyhow!("OpenGL renderer unavailable"))?;
        if software_rendering {
            // SAFETY: eframe makes the OpenGL context current before calling the app builder.
            let renderer = unsafe { gl.get_parameter_string(glow::RENDERER) };
            ensure!(
                renderer.starts_with("llvmpipe") || renderer.starts_with("softpipe"),
                "Software rendering requested, but OpenGL selected {renderer}"
            );
        }
        storyboard::clean_on_startup();
        let renderer = Arc::new(Mutex::new(video::Renderer::new(gl)?));
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert(
            "Roboto".to_owned(),
            Arc::new(FontData::from_static(include_bytes!(
                "../../assets/Roboto.ttf"
            ))),
        );
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "Roboto".to_owned());
        fonts.font_data.insert(
            "Study phonetics".into(),
            Arc::new(FontData::from_static(include_bytes!(
                "../../assets/study-phonetics.ttf"
            ))),
        );
        fonts.families.insert(
            FontFamily::Name("Study phonetics".into()),
            vec!["Study phonetics".into(), "Roboto".into()],
        );
        cc.egui_ctx.set_fonts(fonts);
        let mut visuals = egui::Visuals::dark();
        visuals.window_fill = PANEL_BACKGROUND;
        visuals.window_stroke = egui::Stroke::new(1.0, PANEL_BORDER);
        cc.egui_ctx.set_visuals(visuals);
        cc.egui_ctx.options_mut(|options| {
            // Allow for small pointer movement between pressing and releasing a button.
            options.input_options.max_click_dist = 12.0;
        });
        let title_icon = cc.egui_ctx.load_texture(
            "rivplayer-icon",
            egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            ),
            egui::TextureOptions::LINEAR,
        );
        let ctx = cc.egui_ctx.clone();
        let (sidebar, mouse, playback, hardware_acceleration, waiting) =
            match Self::load_library(&ctx) {
                Ok((sidebar, mouse, playback, hardware_acceleration)) => {
                    (sidebar, mouse, playback, hardware_acceleration, false)
                }
                Err(err) if Library::is_busy(&err) => (
                    Sidebar::new(ctx.clone(), Library::temporary()?, None)?,
                    MouseSettings::default(),
                    PlaybackSettings::default(),
                    !software_rendering,
                    true,
                ),
                Err(err) => return Err(err),
            };
        let mut player = Player::new(move || ctx.request_repaint(), options.mode);
        let decoder = sidebar.db.decoder()?;
        player.restore_volume(playback.volume, playback.muted);
        player.set_rate(playback.rate);
        player.set_voice_boost(playback.voice);
        let mut app = Self {
            media: PlayerState {
                player,
                media_controls: mpris::MediaControls::start(cc.egui_ctx.clone()),
                mpris_seeked: false,
                stopped: false,
                hardware_acceleration,
                show_stats: false,
                decoder,
                nodes: rivplayer::engine::render_nodes(),
                software_rendering,
                requested_audio: None,
                renderer,
                picture: None,
                serial: 0,
                media_generation: 0,
                playback_cue: None,
                storyboard: None,
                network_file: false,
                preview: Preview::new(cc.egui_ctx.clone()),
            },
            subtitles: SubtitleState {
                selected_caption: Captions::Off,
                requested_caption: None,
                subtitle_editor: None,
                translator: Translator::default(),
                variants: Default::default(),
                track_translation: None,
                subtitle_job: None,
                subtitle_optimization: None,
                bitmap_captions: None,
                caption_drag: OverlayDrag::default(),
            },
            study: StudyState {
                condense_preroll: false,
                learning: Learning::default(),
                caption_words: Default::default(),
                frequency_report: None,
            },
            library: LibraryState {
                sidebar,
                library_startup: Some(LibraryStartup {
                    mode: options.mode,
                    path,
                    position: position_explicit.then_some(options.position),
                    retry_at: Instant::now() + LIBRARY_RETRY,
                }),
                path: None,
                queued: None,
                saved_at: Instant::now(),
                history_saved: false,
                history_forgotten: false,
                history_cover: false,
                cover_attempt: Instant::now(),
            },
            playback,
            saved_playback: playback,
            clock: Clock::default(),
            clock_drag: OverlayDrag::default(),
            title: "RivPlayer".into(),
            title_icon,
            last_input: Instant::now(),
            pointer: None,
            fullscreen: false,
            menu: None,
            drag: None,
            wheel_seek: None,
            volume_open: false,
            dialog: None,
            video_dialog: None,
            mouse,
            last_video_click: None,
            layout: Layout::new(cc.winit_window().map(Arc::as_ref)),
        };
        if !waiting {
            app.restore_initial_media(&cc.egui_ctx);
        }
        Ok(app)
    }

    fn apply_decoder(&mut self) {
        let gl = self
            .media
            .renderer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.media.player.configure_decoder(
            self.media.decoder.mode,
            self.media.decoder.node,
            self.media.decoder.direct && gl.direct(),
            gl.render_node(),
        );
    }

    fn save_playback_preferences(&mut self) {
        self.playback.rate = self.media.player.rate();
        self.playback.volume = self.media.player.volume;
        self.playback.muted = self.media.player.muted;
        self.playback.voice = self.media.player.voice_boost();
        if self.playback != self.saved_playback {
            match self
                .library
                .sidebar
                .db
                .save_playback_settings(self.playback)
            {
                Ok(()) => self.saved_playback = self.playback,
                Err(err) => {
                    self.library.sidebar.error = Some(format!("Saving playback settings · {err:#}"))
                }
            }
        }
    }

    fn save_media_preferences(&mut self) {
        if let Some(path) = &self.library.path
            && let Err(err) = self
                .library
                .sidebar
                .db
                .save_media_settings(path, &self.study.learning.media)
        {
            self.library.sidebar.error = Some(format!("Saving media settings · {err:#}"));
        }
    }

    fn finish_overlay_drag(&mut self) {
        let clock_changed = self.clock_drag.finish();
        let caption_changed = self.subtitles.caption_drag.finish();
        if clock_changed || caption_changed {
            self.save_media_preferences();
        }
    }

    fn load_subtitle_file(
        &mut self,
        path: PathBuf,
        show_on_video: bool,
        original: Option<OriginalSubtitles>,
    ) {
        self.subtitles.subtitle_optimization = None;
        self.media.player.set_forward_skip(None);
        self.subtitles.track_translation = None;
        self.subtitles.variants = Default::default();
        self.media.player.load_captions(&path);
        self.subtitles.requested_caption = Some(CaptionRequest {
            path,
            show_on_video,
            original,
        });
    }

    fn update_captions(&mut self) {
        if !self.media.player.captions_loading()
            && let Some(request) = self.subtitles.requested_caption.take()
            && self.media.player.sidecar_path() == Some(request.path.as_path())
        {
            self.study.learning.media.subtitles = SubtitleChoice::Sidecar(Some(request.path));
            self.study.learning.media.original_subtitles = request.original;
            self.subtitles.translator.clear();
            self.playback.captions = request.show_on_video;
            self.save_playback_preferences();
            self.study.learning.cue_loop = None;
            self.sync_repeat();
            self.study.learning.clear_follow();
            self.save_media_preferences();
        }
        let tracks = self
            .media
            .player
            .info
            .as_ref()
            .map_or(&[][..], |i| i.captions.as_slice());
        let selected = match &self.study.learning.media.subtitles {
            SubtitleChoice::Embedded(id) if tracks.iter().any(|track| track.index == *id) => {
                Captions::Track(*id)
            }
            SubtitleChoice::Sidecar(_) | SubtitleChoice::Auto
                if self.media.player.has_sidecar() =>
            {
                Captions::Sidecar
            }
            _ => tracks
                .first()
                .map_or(Captions::Off, |track| Captions::Track(track.index)),
        };
        if self.subtitles.selected_caption != selected {
            self.media.player.set_forward_skip(None);
        }
        self.subtitles.selected_caption = selected;
        self.media.player.captions = if self.playback.captions {
            selected
        } else {
            Captions::Off
        };
        if (self.playback.captions
            || self.library.sidebar.subtitles_open()
            || self.playback.condense)
            && matches!(selected, Captions::Track(_))
        {
            self.media.player.read_transcript();
        }
    }

    fn subtitle_track(&self) -> Option<subtitle_generation::Track> {
        let info = self.media.player.info.as_ref()?;
        let external_audio = self
            .media
            .player
            .active_external_audio_path()
            .map(Path::to_owned);
        (info.current_audio.is_some() || external_audio.is_some()).then_some(
            subtitle_generation::Track {
                video: info.current_video,
                audio: info.current_audio,
                external_audio,
            },
        )
    }

    fn generate_subtitles(&mut self, ctx: &egui::Context, model: subtitle_generation::Model) {
        if self.subtitles.subtitle_work_pending() {
            return;
        }
        let Some((path, track)) = self.library.path.clone().zip(self.subtitle_track()) else {
            return;
        };
        self.subtitles.subtitle_optimization = None;
        self.media.player.notice = None;
        match subtitle_generation::Job::start(
            path,
            track,
            model,
            self.media.media_generation,
            ctx.clone(),
        ) {
            Ok(job) => self.subtitles.subtitle_job = Some(job),
            Err(err) => self.media.player.notice = Some(format!("{err:#}")),
        }
    }

    fn optimize_subtitles(&mut self, ctx: &egui::Context) {
        if self.subtitles.subtitle_work_pending() || self.media.player.captions_loading() {
            return;
        }
        let Some(video) = self.library.path.clone() else {
            return;
        };
        let track = self.subtitles.selected_caption;
        let Some(original) = self
            .study
            .learning
            .media
            .original_subtitles
            .clone()
            .or_else(|| match track {
                Captions::Track(id) => Some(OriginalSubtitles::Embedded(id)),
                Captions::Sidecar => self
                    .media
                    .player
                    .sidecar_path()
                    .map(|path| OriginalSubtitles::Sidecar(path.to_owned())),
                Captions::Off => None,
            })
        else {
            return;
        };
        self.media.player.notice = None;
        self.subtitles.subtitle_optimization = Some(
            match subtitle_optimization::Job::start(
                video,
                self.media.player.cues(track).to_vec(),
                original,
                ctx.clone(),
            ) {
                Ok(job) => SubtitleOptimization::Running(job),
                Err(err) => {
                    self.media.player.notice = Some(format!("Optimizing subtitles · {err:#}"));
                    SubtitleOptimization::finished(ctx, "Could not optimize subtitles", None)
                }
            },
        );
        ctx.request_repaint();
    }

    fn poll_subtitle_optimization(&mut self, ctx: &egui::Context) {
        let Some(state) = self.subtitles.subtitle_optimization.take() else {
            return;
        };
        self.subtitles.subtitle_optimization = match state {
            SubtitleOptimization::Running(mut job) => Some(match job.poll() {
                None => SubtitleOptimization::Running(job),
                Some(Ok(Some(path))) => {
                    self.load_subtitle_file(
                        path.clone(),
                        self.playback.captions,
                        Some(job.original),
                    );
                    SubtitleOptimization::Loading(path)
                }
                Some(Ok(None)) => SubtitleOptimization::finished(
                    ctx,
                    "Optimizing subtitles · 100% (no changes)",
                    Some(100),
                ),
                Some(Err(err)) => {
                    self.media.player.notice = Some(format!("Optimizing subtitles · {err:#}"));
                    SubtitleOptimization::finished(ctx, "Could not optimize subtitles", None)
                }
            }),
            SubtitleOptimization::Loading(path) if !self.media.player.captions_loading() => Some(
                if self.media.player.sidecar_path() == Some(path.as_path()) {
                    SubtitleOptimization::finished(ctx, "Optimizing subtitles · 100%", Some(100))
                } else {
                    SubtitleOptimization::finished(ctx, "Could not load optimized subtitles", None)
                },
            ),
            SubtitleOptimization::Finished { until, .. } => {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    None
                } else {
                    ctx.request_repaint_after(remaining);
                    Some(state)
                }
            }
            state => Some(state),
        };
    }

    fn restore_subtitles(&mut self, ctx: &egui::Context) {
        match self.study.learning.media.original_subtitles.clone() {
            Some(OriginalSubtitles::Sidecar(path)) => {
                self.load_subtitle_file(path, self.playback.captions, None);
            }
            Some(OriginalSubtitles::Embedded(id)) => {
                if self
                    .media
                    .player
                    .info
                    .as_ref()
                    .is_some_and(|info| info.captions.iter().any(|track| track.index == id))
                {
                    self.study.learning.media.original_subtitles = None;
                    self.learning_action(ctx, Learn::Track(Captions::Track(id)));
                } else {
                    self.media.player.notice =
                        Some("The original subtitle track is unavailable.".into());
                }
            }
            None => {}
        }
    }

    fn poll_subtitle_job(&mut self) {
        let Some(job) = &mut self.subtitles.subtitle_job else {
            return;
        };
        let result = loop {
            match job.updates.try_recv() {
                Ok(subtitle_generation::Update::Progress(progress)) => job.progress = progress,
                Ok(subtitle_generation::Update::Finished(result)) => break result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    break Err(anyhow!("Subtitle generation stopped"));
                }
            }
        };
        let job = self.subtitles.subtitle_job.take().unwrap();
        match result {
            Ok(Some(path))
                if job.media_generation == self.media.media_generation
                    && self.subtitle_track().as_ref() == Some(&job.track) =>
            {
                self.load_subtitle_file(path, true, None);
            }
            Ok(_) => {}
            Err(err) => self.media.player.notice = Some(format!("Subtitle generation · {err:#}")),
        }
    }

    fn paint_subtitle_progress(&self, ui: &egui::Ui, rect: Rect, controls: bool) -> bool {
        let (label, percent) = if let Some(optimization) = &self.subtitles.subtitle_optimization {
            optimization.overlay()
        } else {
            let Some(job) = self
                .subtitles
                .subtitle_job
                .as_ref()
                .filter(|job| job.media_generation == self.media.media_generation)
            else {
                return false;
            };
            let (phase, percent) = match job.progress {
                subtitle_generation::Progress::Audio(percent) => ("Preparing audio", percent),
                subtitle_generation::Progress::Speech(percent) => {
                    ("Recognizing speech", Some(percent))
                }
            };
            let label = if job.cancelling() {
                "Cancelling…".into()
            } else {
                percent.map_or_else(
                    || format!("{phase}…"),
                    |percent| format!("{phase} · {percent}%"),
                )
            };
            (label, percent)
        };
        let bottom = caption_bottom(rect, controls);
        let panel = Rect::from_center_size(
            pos2(rect.center().x, bottom - 16.0),
            vec2(264.0_f32.min(rect.width() - 24.0), 32.0),
        );
        let painter = ui.painter();
        painter.rect_filled(panel, 6.0, Color32::from_black_alpha(205));
        painter.text(
            pos2(panel.center().x, panel.top() + 11.0),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(13.0),
            WHITE,
        );
        let track = Rect::from_min_max(panel.min + vec2(10.0, 23.0), panel.max - vec2(10.0, 5.0));
        painter.rect_filled(track, 2.0, Color32::from_white_alpha(50));
        if let Some(percent) = percent.filter(|&percent| percent > 0) {
            let filled = Rect::from_min_size(
                track.min,
                vec2(track.width() * f32::from(percent) / 100.0, track.height()),
            );
            painter.rect_filled(filled, 2.0, RED);
        }
        true
    }

    fn update_external_audio(&mut self) {
        let Some(path) = self.media.requested_audio.as_deref() else {
            return;
        };
        if self.media.player.active_external_audio_path() == Some(path) {
            self.study.learning.media.external_audio = self.media.requested_audio.take();
            self.save_media_preferences();
        } else if self.media.player.external_audio_path() != Some(path)
            || self.media.player.error.is_some()
        {
            self.media.requested_audio = None;
        }
    }

    fn sync_repeat(&mut self) {
        let repeat = self.study.learning.cue_loop.or_else(|| {
            self.study
                .learning
                .ab
                .then(|| self.study.learning.range())
                .flatten()
        });
        self.media.player.set_repeat(repeat);
    }

    fn toggle_transcript(&mut self, ctx: &egui::Context) {
        if self.library.sidebar.subtitles_open() {
            self.library.sidebar.toggle_open();
        } else {
            if self.fullscreen {
                self.fullscreen(ctx, false);
            }
            self.library.sidebar.open_subtitles();
            self.study.learning.clear_follow();
            self.update_captions();
        }
        ctx.request_repaint();
    }

    fn seek_to(&mut self, time: f64) {
        self.seek(time, false);
    }

    fn seek(&mut self, time: f64, manual: bool) {
        self.study.condense_preroll = false;
        self.wheel_seek = None;
        self.media.preview.cancel();
        if self
            .media
            .player
            .repeat()
            .is_some_and(|range| time < range.start || time >= range.end)
        {
            self.study.learning.ab = false;
            self.study.learning.cue_loop = None;
            self.sync_repeat();
        }
        if manual {
            self.media.player.seek_manual(time);
        } else {
            self.media.player.seek(time);
        }
        self.study.learning.clear_follow();
        self.media.mpris_seeked = true;
        self.save_history(false);
    }

    fn learning_action(&mut self, ctx: &egui::Context, command: Learn) {
        if !self.media.player.has_source() {
            return;
        }
        let position = self.media.player.position();
        let position = match command {
            Learn::CueStart if self.study.learning.media.a.is_some() => position,
            Learn::CueEnd if self.study.learning.media.b.is_some() => position,
            Learn::CueStart | Learn::CueEnd => {
                let cues = self.media.player.cues(self.subtitles.selected_caption);
                let Some(cue) = active_cue(cues, position).and_then(|i| cues.get(i)) else {
                    return;
                };
                if matches!(command, Learn::CueStart) {
                    cue.start
                } else {
                    cue.end
                }
            }
            _ => position,
        };
        match command {
            Learn::Translate(index, target) => {
                let cues = self.media.player.cues(self.subtitles.selected_caption);
                if self
                    .media
                    .player
                    .has_text_cues(self.subtitles.selected_caption)
                    && let Some(cue) = cues.get(index)
                    && let Some(video) = &self.library.path
                {
                    self.subtitles.translator.request(
                        ctx,
                        video,
                        &self.library.sidebar.db,
                        cue.text.clone(),
                        TranslationSurface::Sidebar,
                        target,
                    );
                }
            }
            Learn::DismissTranslation => self.subtitles.translator.clear(),
            Learn::Edit(index) => {
                if !self.subtitles.subtitle_work_pending()
                    && !self.media.player.captions_loading()
                    && self
                        .media
                        .player
                        .has_text_cues(self.subtitles.selected_caption)
                    && let Some(editor) = subtitle_editor::Editor::new(
                        &self.media.player,
                        self.subtitles.selected_caption,
                        index,
                    )
                {
                    self.subtitles.subtitle_editor = Some(editor);
                    if self.media.player.is_playing() {
                        self.media.player.play_pause();
                    }
                }
            }
            Learn::Visible => {
                self.playback.captions = !self.playback.captions;
            }
            Learn::Track(track) => {
                self.subtitles.translator.clear();
                if self.subtitles.selected_caption != track {
                    self.subtitles.track_translation = None;
                    self.subtitles.variants = Default::default();
                    self.study.learning.media.original_subtitles = None;
                    if self
                        .subtitles
                        .subtitle_optimization
                        .take()
                        .is_some_and(|state| state.in_progress())
                    {
                        self.subtitles.requested_caption = None;
                    }
                }
                self.study.learning.media.subtitles = match track {
                    Captions::Track(id) => SubtitleChoice::Embedded(id),
                    Captions::Sidecar => SubtitleChoice::Sidecar(
                        self.media.player.sidecar_path().map(Path::to_owned),
                    ),
                    Captions::Off => SubtitleChoice::Auto,
                };
                self.study.learning.cue_loop = None;
                self.study.learning.clear_follow();
                self.sync_repeat();
                self.save_media_preferences();
            }
            Learn::CueStart | Learn::CueEnd => {
                let start = matches!(command, Learn::CueStart);
                if self.study.learning.toggle_cue_mark(start, position) {
                    self.sync_repeat();
                    if let Some(range) = self.study.learning.range() {
                        self.seek_to(range.start);
                        if !self.media.player.is_playing() {
                            self.toggle_playback();
                        }
                    }
                    self.save_media_preferences();
                } else {
                    self.media.player.notice = Some("Choose A before B".into());
                }
            }
            Learn::PlayPause => {
                if !self.study.learning.ab
                    && let Some(range) = self.study.learning.range()
                {
                    self.study.learning.ab = true;
                    self.study.learning.cue_loop = None;
                    self.sync_repeat();
                    self.seek_to(range.start);
                    if !self.media.player.is_playing() {
                        self.toggle_playback();
                    }
                } else {
                    self.toggle_playback();
                }
            }
            Learn::Start => {
                self.study.learning.media.a = Some(position);
                if self.study.learning.range().is_none() {
                    self.study.learning.media.b = None;
                    self.study.learning.ab = false;
                }
                self.study.learning.cue_loop = None;
                self.sync_repeat();
                self.save_media_preferences();
            }
            Learn::End => {
                if let Some(range) = self
                    .study
                    .learning
                    .media
                    .a
                    .and_then(|start| Repeat::new(start, position))
                {
                    self.study.learning.media.b = Some(position);
                    self.study.learning.ab = true;
                    self.study.learning.cue_loop = None;
                    self.sync_repeat();
                    self.seek_to(range.start);
                    self.save_media_preferences();
                }
            }
            Learn::Toggle => {
                if let Some(range) = self.study.learning.range() {
                    self.study.learning.ab = !self.study.learning.ab;
                    self.study.learning.cue_loop = None;
                    self.sync_repeat();
                    if self.study.learning.ab && (position < range.start || position >= range.end) {
                        self.seek_to(range.start);
                    }
                }
            }
            Learn::Reset => {
                self.study.learning.media.a = None;
                self.study.learning.media.b = None;
                self.study.learning.ab = false;
                self.study.learning.cue_loop = None;
                self.sync_repeat();
                self.save_media_preferences();
            }
            Learn::CueLoop if self.study.learning.cue_loop.is_some() => {
                self.study.learning.cue_loop = None;
                self.sync_repeat();
            }
            Learn::Go(_)
            | Learn::Previous
            | Learn::Next
            | Learn::Replay
            | Learn::CueLoop
            | Learn::RepeatLine(_) => {
                let cues = self.media.player.cues(self.subtitles.selected_caption);
                let before = cues.partition_point(|cue| cue.start <= position + 0.012);
                let current = active_cue(cues, position + 0.012);
                let index = match command {
                    Learn::Go(i) | Learn::RepeatLine(i) => Some(i),
                    Learn::Previous => current.map_or(before.checked_sub(1), |i| i.checked_sub(1)),
                    Learn::Next => Some(before),
                    Learn::Replay => current.or_else(|| before.checked_sub(1)),
                    Learn::CueLoop => current,
                    _ => None,
                };
                let Some((index, cue)) = index.and_then(|i| cues.get(i).map(|cue| (i, cue))) else {
                    return;
                };
                let time = cue.start.max(0.0);
                let end = self
                    .media
                    .player
                    .duration()
                    .map_or(cue.end, |duration| cue.end.min(duration));
                let range = Repeat::new(time, end);
                let start_loop = matches!(command, Learn::CueLoop | Learn::RepeatLine(_));
                let loop_line = start_loop || self.study.learning.cue_loop.is_some();
                if loop_line {
                    self.study.learning.ab = false;
                    self.study.learning.cue_loop = range;
                    self.sync_repeat();
                }
                self.study.learning.select_row(index);
                if start_loop || matches!(command, Learn::Replay) {
                    if !loop_line {
                        self.study.learning.ab = false;
                        self.sync_repeat();
                    }
                    self.media.player.play_from(time);
                    self.save_history(false);
                } else {
                    self.seek_to(time);
                }
            }
        }
        self.update_captions();
        self.save_playback_preferences();
        ctx.request_repaint();
    }

    fn fullscreen(&mut self, ctx: &egui::Context, active: bool) {
        self.fullscreen = active;
        self.last_input = Instant::now();
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(active));
    }

    fn toggle_playback(&mut self) {
        self.media.player.play_pause();
        if self.media.player.is_playing() {
            self.study.learning.clear_follow();
            self.media.stopped = false;
            self.clock.elapsed = None;
        }
        self.media.playback_cue = Some(PlaybackCue::new(self.media.player.is_playing()));
        if !self.media.player.is_playing() {
            self.save_history(true);
        }
    }

    fn playlist_step(&mut self, ctx: &egui::Context, forward: bool, paused: bool) {
        let Some(queue) = self.library.queued else {
            return;
        };
        let stopped = self.media.stopped || self.media.player.ended();
        match self.library.sidebar.adjacent(queue, forward) {
            Ok(Some((path, item))) => {
                self.open(ctx, path, None, Some(item), paused);
                self.media.stopped = stopped && paused;
            }
            Ok(None) => {}
            Err(err) => self.library.sidebar.error = Some(format!("{err:#}")),
        }
    }

    fn handle_media_controls(&mut self, ctx: &egui::Context) {
        use mpris::Command;
        for _ in 0..32 {
            let Ok(command) = self.media.media_controls.commands.try_recv() else {
                break;
            };
            let playing = self.media.player.is_playing();
            let loaded = self.media.player.has_source();
            let playable = loaded && self.media.player.error.is_none();
            match command {
                Command::Raise => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Command::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Command::Next => self.playlist_step(ctx, true, !playing),
                Command::Previous => self.playlist_step(ctx, false, !playing),
                Command::Pause if playing => self.toggle_playback(),
                Command::Play if loaded && !playing => self.toggle_playback(),
                Command::PlayPause if loaded => self.toggle_playback(),
                Command::Stop if loaded && !self.media.stopped => {
                    if playing {
                        self.toggle_playback();
                    }
                    self.media.stopped = true;
                    self.seek_to(0.0);
                }
                Command::Seek(offset) if playable && self.media.player.info.is_some() => {
                    let target = (self.media.player.position() + offset).max(0.0);
                    if self.media.player.duration().is_some_and(|end| target > end) {
                        self.playlist_step(ctx, true, !playing);
                    } else {
                        self.seek_to(target);
                    }
                }
                Command::SetPosition(id, time)
                    if playable
                        && self.media.player.info.is_some()
                        && id.as_str() == mpris::track_id(self.media.media_generation).as_str()
                        && time >= 0.0
                        && self.media.player.duration().is_none_or(|end| time <= end) =>
                {
                    self.seek_to(time);
                }
                Command::Open(path) if readable_file(&path) && !is_caption(&path) => {
                    self.open(ctx, path, None, None, false);
                }
                Command::Rate(rate, reply) => {
                    if self.media.player.rate() != rate {
                        self.media.player.set_rate(rate);
                    }
                    self.publish_media_controls();
                    let _ = reply.try_send(());
                }
                Command::Volume(volume, reply) => {
                    self.media.player.set_volume(volume as f32);
                    self.publish_media_controls();
                    let _ = reply.try_send(());
                }
                _ => {}
            }
        }
        if !self.media.media_controls.commands.is_empty() {
            ctx.request_repaint();
        }
    }

    fn publish_media_controls(&mut self) {
        let (next, previous) = self
            .library
            .sidebar
            .queue_availability(self.library.queued)
            .unwrap_or_default();
        let can_play = self.media.player.has_source() && self.media.player.error.is_none();
        let status = if !can_play || self.media.player.ended() || self.media.stopped {
            mpris::Status::Stopped
        } else if self.media.player.is_playing() {
            mpris::Status::Playing
        } else {
            mpris::Status::Paused
        };
        self.media.media_controls.update(
            self.library
                .path
                .as_deref()
                .map(|path| (self.media.media_generation, path, self.title.as_str())),
            self.media.player.duration(),
            mpris::Playback {
                status,
                position: self.media.player.position(),
                advancing: status == mpris::Status::Playing && !self.media.player.is_loading(),
                rate: self.media.player.rate(),
                volume: if self.media.player.muted {
                    0.0
                } else {
                    f64::from(self.media.player.volume)
                },
                next,
                previous,
                can_seek: can_play && self.media.player.info.is_some(),
                can_play,
            },
            std::mem::take(&mut self.media.mpris_seeked),
        );
    }

    fn video_click(&mut self, ctx: &egui::Context, action: ClickAction) {
        match action {
            ClickAction::Nothing => {}
            ClickAction::Playback => self.toggle_playback(),
            ClickAction::Fullscreen => self.fullscreen(ctx, !self.fullscreen),
        }
    }

    fn video_context_menu(&mut self, response: &egui::Response) {
        response.context_menu(|ui| {
            ui.set_min_width(172.0);
            let mut open = false;
            ui.menu_button("File", |ui| {
                if ui.button("Open…").clicked() {
                    open = true;
                    ui.close();
                }
            });
            if open {
                self.menu = None;
                self.picker(ui.ctx(), Picker::Media);
                ui.close();
            }
            if ui.button("Settings").clicked() {
                self.menu = None;
                self.video_dialog = Some(dialogs::Dialog::Settings(Default::default()));
                ui.close();
            }
            if self.media.player.has_source() && ui.button("File Information").clicked() {
                self.menu = None;
                self.video_dialog = Some(dialogs::Dialog::FileInformation);
                ui.close();
            }
            if let Some(action) = overlays::time_menu(ui, self.playback.time) {
                self.time_action(ui.ctx(), action);
            }
        });
    }

    fn time_action(&mut self, ctx: &egui::Context, action: TimeAction) {
        self.menu = None;
        match action {
            TimeAction::ToggleClock => {
                self.playback.time.show_clock = !self.playback.time.show_clock;
                self.save_playback_preferences();
            }
            TimeAction::ToggleRemaining => {
                self.playback.time.show_remaining = !self.playback.time.show_remaining;
                self.save_playback_preferences();
            }
            TimeAction::Alarm => self.video_dialog = Some(dialogs::Dialog::Alarm),
        }
        ctx.request_repaint();
    }

    fn show_subtitle_editor(&mut self, ctx: &egui::Context) {
        let Some((editor, video)) = self
            .subtitles
            .subtitle_editor
            .as_mut()
            .zip(self.library.path.as_deref())
        else {
            return;
        };
        match editor.show(ctx, video, &self.media.player) {
            Some(subtitle_editor::Outcome::Saved(path)) => {
                self.subtitles.subtitle_editor = None;
                self.load_subtitle_file(
                    path,
                    self.playback.captions,
                    self.study.learning.media.original_subtitles.clone(),
                );
            }
            Some(subtitle_editor::Outcome::Close) => self.subtitles.subtitle_editor = None,
            None => {}
        }
    }

    fn show_video_dialog(&mut self, ctx: &egui::Context, video: Rect) {
        let Some(dialog) = &mut self.video_dialog else {
            return;
        };
        let prior = self.mouse;
        let network_previews = self.playback.network_previews;
        let clock_size = self.playback.time.clock_size;
        let translation_enabled = self.playback.translation_enabled;
        let mut hardware_acceleration = self.media.hardware_acceleration;
        let prior_decoder = self.media.decoder;
        if dialogs::show(
            dialog,
            ctx,
            video,
            self.library.path.as_deref(),
            &self.media.player,
            self.media.picture.as_deref(),
            dialogs::Inputs {
                mouse: &mut self.mouse,
                clock_size: &mut self.playback.time.clock_size,
                translation_enabled: &mut self.playback.translation_enabled,
                network_previews: &mut self.playback.network_previews,
                decoder: &mut self.media.decoder,
                nodes: &self.media.nodes,
                hardware_acceleration: &mut hardware_acceleration,
                software_rendering: self.media.software_rendering,
                clock: &mut self.clock,
            },
        ) {
            self.video_dialog = None;
        }
        if prior_decoder != self.media.decoder {
            if let Err(err) = self.library.sidebar.db.save_decoder(self.media.decoder) {
                self.library.sidebar.error = Some(err.to_string());
            }
            self.apply_decoder();
        }
        if self.mouse != prior
            && let Err(err) = self.library.sidebar.db.save_mouse_settings(self.mouse)
        {
            self.library.sidebar.error = Some(format!("Saving mouse settings · {err:#}"));
        }
        if translation_enabled && !self.playback.translation_enabled {
            self.subtitles.translator.clear();
            self.subtitles.translator.stop();
        }
        if network_previews != self.playback.network_previews && self.media.network_file {
            self.media.storyboard = None;
        }
        if network_previews != self.playback.network_previews
            || self.playback.time.clock_size != clock_size
            || self.playback.translation_enabled != translation_enabled
        {
            self.save_playback_preferences();
        }
        if self.media.hardware_acceleration != hardware_acceleration {
            match self
                .library
                .sidebar
                .db
                .save_hardware_acceleration(hardware_acceleration)
            {
                Ok(()) => self.media.hardware_acceleration = hardware_acceleration,
                Err(err) => {
                    self.library.sidebar.error = Some(format!("Saving graphics settings · {err:#}"))
                }
            }
        }
    }
}

fn fit(rect: Rect, size: Vec2) -> Rect {
    Rect::from_center_size(
        rect.center(),
        size * (rect.width() / size.x).min(rect.height() / size.y),
    )
}

fn readable_file(path: &Path) -> bool {
    path.is_file() && File::open(path).is_ok()
}

fn library_drop_files(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for path in paths {
        if !path.is_dir() {
            files.push(path);
            continue;
        }
        let start = files.len();
        let mut folders = vec![path];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = fs::read_dir(folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.push(path);
                } else if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        MEDIA_EXTENSIONS
                            .iter()
                            .any(|media| ext.eq_ignore_ascii_case(media))
                    })
                {
                    files.push(path);
                }
            }
        }
        files[start..].sort_unstable();
    }
    files
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.poll_library(ctx) {
            return;
        }
        if let Some(dialog) = &self.dialog {
            match dialog.result.try_recv() {
                Ok(files) => {
                    let kind = dialog.kind;
                    let stale = dialog
                        .media_generation
                        .is_some_and(|generation| generation != self.media.media_generation);
                    self.dialog = None;
                    if stale {
                        if !files.is_empty() {
                            self.media.player.notice =
                                Some("The video changed before a file was selected".into());
                        }
                    } else if matches!(kind, Picker::Audio) {
                        if let Some(path) = files.into_iter().next() {
                            let path = path.canonicalize().unwrap_or(path);
                            self.media.requested_audio = Some(path.clone());
                            self.media.player.select_external_audio(Some(path));
                        }
                    } else {
                        self.load_files(
                            ctx,
                            files,
                            matches!(kind, Picker::Playlist).then_some(Tab::Playlist),
                        );
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.dialog = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let dropped = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .collect::<Vec<_>>()
        });
        if !dropped.is_empty() {
            let (_, panel) = Layout::regions(ctx.content_rect(), self.library.sidebar.open);
            let destination = self.library.sidebar.drop_tab().filter(|_| {
                panel
                    .zip(self.layout.pointer(ctx))
                    .is_some_and(|(panel, point)| panel.contains(point))
            });
            let files = if destination.is_some() {
                library_drop_files(dropped)
            } else {
                dropped
            };
            self.load_files(ctx, files, destination);
        }
        let was_playing = self.media.player.is_playing();
        self.handle_media_controls(ctx);
        self.keyboard(ctx);
        if let Some(seek) = &self.wheel_seek {
            if let Some(wait) = seek.due.checked_duration_since(Instant::now()) {
                ctx.request_repaint_after(wait);
            } else {
                self.seek(seek.target, true);
            }
        }
        if self.drag.is_some() || self.wheel_seek.is_some() {
            self.media.player.set_forward_skip(None);
        }
        if std::mem::take(
            &mut self
                .media
                .renderer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retry_upload,
        ) {
            self.media.picture = None;
            self.media.player.configure_decoder(
                self.media.decoder.mode,
                self.media.decoder.node,
                false,
                None,
            );
        }
        if let Some(picture) = self.media.player.tick() {
            self.media.picture = Some(Arc::new(picture.picture));
            self.media.serial = self.media.serial.wrapping_add(1);
        }
        if let (Some(file), Some(info)) = (&self.library.path, &self.media.player.info)
            && let (Some(track), Some(duration)) = (info.current_video, info.duration)
            && self
                .media
                .storyboard
                .as_ref()
                .is_none_or(|board| board.track() != track)
        {
            self.media.storyboard = Some(storyboard::Storyboard::start(
                file.clone(),
                track,
                info.start,
                duration,
                !self.media.network_file || self.playback.network_previews,
                ctx.clone(),
            ));
        }
        if self.media.player.take_forward_seeked() {
            self.study.condense_preroll = self.media.player.is_loading();
            self.media.preview.cancel();
            self.study.learning.clear_follow();
            self.media.mpris_seeked = true;
        } else if !self.media.player.is_loading() {
            self.study.condense_preroll = false;
        }
        self.update_external_audio();
        self.poll_subtitle_job();
        self.subtitles.translator.poll(ctx);
        if let Err(error) = self.subtitles.variants.poll(ctx) {
            self.media.player.notice = Some(format!("Subtitle variant · {error:#}"));
        }
        if self.study.learning.media.study {
            study::warm_dictionary();
        }
        if let (Some(job), Some(video)) =
            (&mut self.subtitles.track_translation, &self.library.path)
        {
            match job.poll(ctx, video, &self.library.sidebar.db) {
                Ok(Some(path)) if job.show_generated_track() => {
                    let original = job.original.clone();
                    self.subtitles.variants.track_finished(job.engine);
                    let variants = std::mem::take(&mut self.subtitles.variants);
                    self.load_subtitle_file(path, true, Some(original));
                    self.subtitles.variants = variants;
                }
                Ok(Some(_)) => self.subtitles.track_translation = None,
                Err(error) => {
                    self.media.player.notice = Some(format!("Track translation · {error:#}"));
                    job.pause();
                }
                Ok(None) => {}
            }
        }
        if self.clock.tick(
            ctx,
            self.playback.time.show_clock && self.media.player.has_source(),
        ) {
            if self.media.player.is_playing() {
                self.toggle_playback();
            }
        } else if self.media.player.is_playing() {
            self.clock.elapsed = None;
        }
        self.update_captions();
        self.poll_subtitle_optimization(ctx);
        self.condense_playback(ctx);
        self.save_playback_preferences();
        if !self.library.history_saved
            || (self.media.picture.is_some()
                && !self.library.history_cover
                && self.library.cover_attempt.elapsed() >= Duration::from_millis(600))
            || (was_playing && !self.media.player.is_playing())
            || (self.media.player.is_playing()
                && self.library.saved_at.elapsed() >= Duration::from_secs(5))
        {
            self.save_history(true);
        }
        if was_playing
            && self.media.player.ended()
            && self.wheel_seek.is_none()
            && self.clock.elapsed.is_none()
        {
            if self.playback.loop_video {
                self.media.player.play_from(0.0);
                self.study.learning.clear_follow();
            } else {
                self.playlist_step(ctx, true, false);
            }
        }
        self.publish_media_controls();
        if let Some(delay) = self.media.player.repaint_after() {
            ctx.request_repaint_after(delay);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.library.library_startup.is_some() {
            let center = ui.max_rect().center();
            ui.put(
                Rect::from_center_size(center - vec2(0.0, 13.0), vec2(22.0, 22.0)),
                egui::Spinner::new().size(22.0),
            );
            ui.painter().text(
                center + vec2(0.0, 19.0),
                Align2::CENTER_CENTER,
                "Waiting for the media library…",
                FontId::proportional(14.0),
                WHITE,
            );
            return;
        }
        let ctx = ui.ctx().clone();
        let workspace = ui.max_rect();
        let aspect = self.media.picture_aspect();
        let show_panel = self.layout.update(
            &ctx,
            frame.winit_window().map(Arc::as_ref),
            workspace.size(),
            self.library.sidebar.open,
            aspect,
            self.fullscreen,
        );
        let (screen, panel) = Layout::regions(workspace, show_panel);
        if let Some(panel) = panel {
            self.show_sidebar(ui, panel, &ctx);
        }
        ui.set_clip_rect(screen.intersect(ui.clip_rect()));
        let (pointer, activity) = ui.input(|i| {
            (
                i.pointer.hover_pos(),
                i.pointer.any_pressed()
                    || i.events.iter().any(|event| {
                        matches!(
                            event,
                            egui::Event::Key { pressed: true, .. } | egui::Event::MouseWheel { .. }
                        )
                    }),
            )
        });
        if self.pointer != pointer || activity {
            self.last_input = Instant::now();
        }
        self.pointer = pointer;

        let show_chrome = !self.media.player.is_playing()
            || (self.media.player.is_loading() && !self.study.condense_preroll)
            || self.menu.is_some()
            || matches!(self.video_dialog, Some(dialogs::Dialog::Alarm))
            || self.drag.is_some()
            || self.volume_open
            || self.last_input.elapsed() < Duration::from_millis(2700)
            || pointer
                .is_some_and(|p| screen.contains(p) && p.y > screen.bottom() - SEEK_OFFSET - 16.0);
        let show_controls =
            show_chrome || (self.study.learning.media.study && self.playback.keep_study_controls);
        if !show_chrome && self.fullscreen {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        ui.painter().rect_filled(screen, 0.0, Color32::BLACK);
        let video_rect = aspect.map(|aspect| {
            Rect::from_center_size(screen.center(), layout::fit_size(screen.size(), aspect))
        });
        if let Some(picture) = &self.media.picture
            && let Some(rect) = video_rect
        {
            video::paint(
                ui.painter(),
                rect,
                self.media.renderer.clone(),
                picture.clone(),
                self.media.serial,
            );
        }

        if self.media.show_stats && self.media.player.has_source() {
            let mut text = self.media.player.diagnostics();
            if let Some(node) = self.media.player.info.as_ref().and_then(|i| i.device) {
                #[cfg(feature = "vaapi")]
                let direct = self.media.picture.as_ref().is_some_and(|p| p.dma.is_some());
                #[cfg(not(feature = "vaapi"))]
                let direct = false;
                text.push_str(&format!(
                    "\nGPU     renderD{node}  {}",
                    if direct { "DMA-BUF" } else { "upload" }
                ));
            }
            let galley = ui
                .painter()
                .layout_no_wrap(text, egui::FontId::monospace(14.), WHITE);
            let pos = screen.min + vec2(20., 56.);
            ui.painter().rect_filled(
                Rect::from_min_size(pos, galley.size()).expand(9.),
                6.,
                Color32::from_black_alpha(205),
            );
            ui.painter().galley(pos, galley, WHITE);
        }
        let video_hit = Rect::from_min_max(
            screen.min + vec2(0.0, 48.0),
            screen.max - vec2(0.0, SEEK_OFFSET + 13.0),
        );
        let response = ui.interact(
            video_hit,
            ui.scope_id().with("video-surface"),
            Sense::click(),
        );
        self.video_context_menu(&response);
        if !self.media.player.has_source() {
            self.empty(ui, screen);
            self.title_bar(ui, screen);
            self.show_video_dialog(&ctx, screen);
            return;
        }

        if response.double_clicked() {
            let first = self.last_video_click.take();
            if first != Some(self.mouse.double) {
                // Single clicks act immediately. Reverse their toggle if a second click follows.
                if let Some(first) = first {
                    self.video_click(&ctx, first);
                    if first == ClickAction::Playback {
                        self.media.playback_cue = None;
                    }
                }
                self.video_click(&ctx, self.mouse.double);
            }
        } else if response.clicked() {
            self.last_video_click = None;
            if self.menu.take().is_none() {
                self.video_click(&ctx, self.mouse.single);
                self.last_video_click = Some(self.mouse.single);
            }
        }

        let position = self.media.player.position();
        let gpu_error = self
            .media
            .renderer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .error
            .clone();
        if let Some(err) = self.media.player.error.as_ref().or(gpu_error.as_ref()) {
            let galley = ui.painter().layout(
                err.to_owned(),
                FontId::proportional(16.0),
                WHITE,
                screen.width() * 0.7,
            );
            let box_rect = Rect::from_center_size(screen.center(), galley.size());
            ui.painter()
                .rect_filled(box_rect.expand(18.0), 10.0, Color32::from_black_alpha(230));
            ui.painter().galley(box_rect.min, galley, WHITE);
        } else if self.media.player.is_loading() && self.media.picture.is_none() {
            ui.put(
                Rect::from_center_size(screen.center(), vec2(40.0, 40.0)),
                egui::Spinner::new().size(36.0),
            );
        }
        if show_chrome {
            self.title_bar(ui, screen);
        }
        if show_controls {
            self.control_bar(ui, screen, position);
            if let Some(notice) = &self.media.player.notice {
                let at = Rect::from_min_max(
                    pos2(screen.left() + 18.0, screen.bottom() - 94.0),
                    pos2(screen.right() - 20.0, screen.bottom() - 72.0),
                );
                ui.put(
                    at,
                    egui::Label::new(RichText::new(notice).size(12.0)).truncate(),
                );
            }
        }
        if !self.paint_subtitle_progress(ui, screen, show_controls) {
            self.paint_captions(ui, screen, video_rect, show_controls, position);
        }
        if self.playback.time.show_clock || self.playback.time.show_remaining {
            self.clock.paint(
                ui,
                screen,
                self.playback.time,
                self.media
                    .player
                    .duration()
                    .map(|duration| (duration, position)),
                &mut self.clock_drag,
                &mut self.study.learning.media.clock,
            );
        }
        self.clock.paint_alarm(ui, video_rect.unwrap_or(screen));
        if !ui.input(|i| i.pointer.primary_down()) {
            self.finish_overlay_drag();
        }
        // Controls and overlays get first use of the wheel in their hover areas.
        if response.hovered()
            && self.menu.is_none()
            && self.video_dialog.is_none()
            && self.subtitles.subtitle_editor.is_none()
            && self.dialog.is_none()
            && self.drag.is_none()
            && !egui::Popup::is_any_open(&ctx)
        {
            let steps = wheel_step(&ctx);
            if steps != 0.0 {
                self.queue_wheel_seek(&ctx, steps);
            }
        }
        if !show_controls {
            self.media.preview.cancel();
        }
        if let Some(menu) = self.menu {
            self.settings(&ctx, screen, menu);
        }
        if self
            .media
            .playback_cue
            .as_ref()
            .is_some_and(|cue| !cue.paint(ui, screen))
        {
            self.media.playback_cue = None;
        }
        self.show_video_dialog(&ctx, screen);
        self.show_subtitle_editor(&ctx);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.subtitles.translator.stop();
        if let Some(job) = self.subtitles.subtitle_job.take() {
            job.stop();
        }
        self.finish_overlay_drag();
        self.save_playback_preferences();
        self.save_history(true);
        if let Some(gl) = gl {
            self.media
                .renderer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .destroy(gl);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_drop_expands_folders_in_order() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let folder = temp.path().join("folder");
        let nested = folder.join("nested");
        fs::create_dir_all(&nested)?;
        let audio = folder.join("a.mp3");
        let video = nested.join("b.MKV");
        for file in [
            &video,
            &audio,
            &folder.join("notes.txt"),
            &nested.join("b.srt"),
        ] {
            fs::write(file, [])?;
        }
        std::os::unix::fs::symlink(&folder, nested.join("loop"))?;
        let direct = temp.path().join("explicit-file");
        fs::write(&direct, [])?;

        assert_eq!(
            library_drop_files(vec![folder, direct.clone()]),
            vec![audio, video, direct]
        );
        Ok(())
    }
}
