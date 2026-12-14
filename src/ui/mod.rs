mod captions_view;
mod chrome;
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
        eprintln!(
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

struct App {
    show_stats: bool,
    decoder: library::DecoderSettings,
    nodes: Vec<u16>,
    player: Player,
    media_controls: mpris::MediaControls,
    mpris_seeked: bool,
    condense_preroll: bool,
    stopped: bool,
    learning: Learning,
    playback: PlaybackSettings,
    saved_playback: PlaybackSettings,
    hardware_acceleration: bool,
    software_rendering: bool,
    selected_caption: Captions,
    requested_caption: Option<CaptionRequest>,
    subtitle_editor: Option<subtitle_editor::Editor>,
    translator: Translator,
    variants: cue_variants::Variants,
    caption_words: study::CaptionWords,
    frequency_report: Option<[usize; 6]>,
    track_translation: Option<subtitle_translation::TrackTranslation>,
    requested_audio: Option<PathBuf>,
    subtitle_job: Option<subtitle_generation::Job>,
    subtitle_optimization: Option<SubtitleOptimization>,
    renderer: Arc<Mutex<video::Renderer>>,
    picture: Option<Arc<Picture>>,
    bitmap_captions: Option<BitmapOverlay>,
    clock: Clock,
    clock_drag: OverlayDrag,
    caption_drag: OverlayDrag,
    serial: u64,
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
    media_generation: u64,
    video_dialog: Option<dialogs::Dialog>,
    mouse: MouseSettings,
    last_video_click: Option<ClickAction>,
    sidebar: Sidebar,
    library_startup: Option<LibraryStartup>,
    layout: Layout,
    playback_cue: Option<PlaybackCue>,
    preview: Preview,
    storyboard: Option<storyboard::Storyboard>,
    network_file: bool,
    path: Option<PathBuf>,
    queued: Option<QueueItem>,
    saved_at: Instant,
    history_saved: bool,
    history_forgotten: bool,
    history_cover: bool,
    cover_attempt: Instant,
}

impl App {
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
            player,
            media_controls: mpris::MediaControls::start(cc.egui_ctx.clone()),
            mpris_seeked: false,
            condense_preroll: false,
            stopped: false,
            learning: Learning::default(),
            playback,
            saved_playback: playback,
            hardware_acceleration,
            show_stats: false,
            decoder,
            nodes: rivplayer::engine::render_nodes(),
            software_rendering,
            selected_caption: Captions::Off,
            requested_caption: None,
            subtitle_editor: None,
            translator: Translator::default(),
            variants: Default::default(),
            caption_words: Default::default(),
            frequency_report: None,
            track_translation: None,
            requested_audio: None,
            subtitle_job: None,
            subtitle_optimization: None,
            renderer,
            picture: None,
            bitmap_captions: None,
            clock: Clock::default(),
            clock_drag: OverlayDrag::default(),
            caption_drag: OverlayDrag::default(),
            serial: 0,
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
            media_generation: 0,
            video_dialog: None,
            mouse,
            last_video_click: None,
            sidebar,
            library_startup: Some(LibraryStartup {
                mode: options.mode,
                path,
                position: position_explicit.then_some(options.position),
                retry_at: Instant::now() + LIBRARY_RETRY,
            }),
            layout: Layout::new(cc.winit_window().map(Arc::as_ref)),
            playback_cue: None,
            storyboard: None,
            network_file: false,
            preview: Preview::new(cc.egui_ctx.clone()),
            path: None,
            queued: None,
            saved_at: Instant::now(),
            history_saved: false,
            history_forgotten: false,
            history_cover: false,
            cover_attempt: Instant::now(),
        };
        if !waiting {
            app.restore_initial_media(&cc.egui_ctx);
        }
        Ok(app)
    }

    fn apply_decoder(&mut self) {
        let gl = self.renderer.lock().unwrap();
        self.player.configure_decoder(
            self.decoder.mode,
            self.decoder.node,
            self.decoder.direct && gl.direct(),
            gl.render_node(),
        );
    }

    fn restore_initial_media(&mut self, ctx: &egui::Context) {
        let Some(startup) = self.library_startup.take() else {
            return;
        };
        if startup.mode != DecodeMode::Auto {
            self.decoder.mode = startup.mode;
        }
        self.apply_decoder();
        if let Some(path) = startup.path {
            self.open(ctx, path, startup.position, None, false);
        } else {
            match self.sidebar.db.last_video() {
                Ok(Some((path, position))) if readable_file(&path) => {
                    self.open(ctx, path, Some(position), None, true);
                }
                Ok(_) => {}
                Err(err) => self.sidebar.error = Some(format!("{err:#}")),
            }
        }
    }

    fn load_library(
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

    fn poll_library(&mut self, ctx: &egui::Context) -> bool {
        let Some(startup) = &mut self.library_startup else {
            return true;
        };
        if let Some(wait) = startup.retry_at.checked_duration_since(Instant::now()) {
            ctx.request_repaint_after(wait);
            return false;
        }
        match Self::load_library(ctx) {
            Ok((sidebar, mouse, playback, hardware_acceleration)) => {
                self.sidebar = sidebar;
                match self.sidebar.db.decoder() {
                    Ok(settings) => self.decoder = settings,
                    Err(err) => self.sidebar.error = Some(err.to_string()),
                }
                self.mouse = mouse;
                self.player.restore_volume(playback.volume, playback.muted);
                self.player.set_rate(playback.rate);
                self.player.set_voice_boost(playback.voice);
                self.playback = playback;
                self.saved_playback = playback;
                self.hardware_acceleration = hardware_acceleration;
            }
            Err(err) if Library::is_busy(&err) => {
                startup.retry_at = Instant::now() + LIBRARY_RETRY;
                ctx.request_repaint_after(LIBRARY_RETRY);
                return false;
            }
            Err(err) => self.sidebar.error = Some(format!("Temporary library · {err:#}")),
        }
        self.restore_initial_media(ctx);
        true
    }

    fn open(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        position: Option<f64>,
        queue: Option<QueueItem>,
        paused: bool,
    ) {
        if is_caption(&path) && self.player.has_source() {
            let path = path.canonicalize().unwrap_or(path);
            self.load_subtitle_file(path, true, None);
            return;
        }
        self.finish_overlay_drag();
        self.save_history(false);
        let path = path.canonicalize().unwrap_or(path);
        let position = position.unwrap_or_else(|| {
            self.sidebar.db.resume(&path).unwrap_or_else(|err| {
                self.sidebar.error = Some(format!("{err:#}"));
                0.0
            })
        });
        self.track_translation = None;
        self.variants = Default::default();
        self.storyboard = None;
        self.preview.invalidate(&path);
        self.network_file = storyboard::is_network_file(&path);
        self.path = Some(path.clone());
        self.media_generation = self.media_generation.wrapping_add(1);
        self.learning =
            Learning::new(self.sidebar.db.media_settings(&path).unwrap_or_else(|err| {
                self.sidebar.error = Some(format!("{err:#}"));
                Default::default()
            }));
        self.selected_caption = Captions::Off;
        self.requested_caption = None;
        self.subtitle_optimization = None;
        self.subtitle_editor = None;
        self.condense_preroll = false;
        self.translator.clear();
        self.requested_audio = None;
        self.queued = queue;
        self.stopped = false;
        self.history_saved = false;
        self.history_forgotten = false;
        self.history_cover = false;
        self.cover_attempt = Instant::now();
        self.title = library::title(&path);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "{} — RivPlayer",
            self.title
        )));
        self.picture = None;
        self.layout.new_file();
        self.playback_cue = None;
        self.drag = None;
        self.wheel_seek = None;
        self.menu = None;
        self.video_dialog = None;
        self.last_video_click = None;
        self.last_input = Instant::now();
        let source = Arc::new(LocalFile(path));
        if let Some(optimized) = source.optimized_sidecar() {
            self.learning.media.subtitles = SubtitleChoice::Sidecar(Some(optimized));
        }
        self.player.open_with_audio(
            source,
            position,
            !paused,
            self.learning.media.video,
            self.learning.media.audio,
            self.learning.media.external_audio.clone(),
        );
        if let SubtitleChoice::Sidecar(Some(path)) = &self.learning.media.subtitles
            && readable_file(path)
        {
            self.player.load_captions(path);
        }
    }

    fn save_playback_preferences(&mut self) {
        self.playback.rate = self.player.rate();
        self.playback.volume = self.player.volume;
        self.playback.muted = self.player.muted;
        self.playback.voice = self.player.voice_boost();
        if self.playback != self.saved_playback {
            match self.sidebar.db.save_playback_settings(self.playback) {
                Ok(()) => self.saved_playback = self.playback,
                Err(err) => {
                    self.sidebar.error = Some(format!("Saving playback settings · {err:#}"))
                }
            }
        }
    }

    fn save_media_preferences(&mut self) {
        if let Some(path) = &self.path
            && let Err(err) = self
                .sidebar
                .db
                .save_media_settings(path, &self.learning.media)
        {
            self.sidebar.error = Some(format!("Saving media settings · {err:#}"));
        }
    }

    fn finish_overlay_drag(&mut self) {
        let clock_changed = self.clock_drag.finish();
        let caption_changed = self.caption_drag.finish();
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
        self.subtitle_optimization = None;
        self.player.set_forward_skip(None);
        self.track_translation = None;
        self.variants = Default::default();
        self.player.load_captions(&path);
        self.requested_caption = Some(CaptionRequest {
            path,
            show_on_video,
            original,
        });
    }

    fn update_captions(&mut self) {
        if !self.player.captions_loading()
            && let Some(request) = self.requested_caption.take()
            && self.player.sidecar_path() == Some(request.path.as_path())
        {
            self.learning.media.subtitles = SubtitleChoice::Sidecar(Some(request.path));
            self.learning.media.original_subtitles = request.original;
            self.translator.clear();
            self.playback.captions = request.show_on_video;
            self.save_playback_preferences();
            self.learning.cue_loop = None;
            self.sync_repeat();
            self.learning.clear_follow();
            self.save_media_preferences();
        }
        let tracks = self
            .player
            .info
            .as_ref()
            .map_or(&[][..], |i| i.captions.as_slice());
        let selected = match &self.learning.media.subtitles {
            SubtitleChoice::Embedded(id) if tracks.iter().any(|track| track.index == *id) => {
                Captions::Track(*id)
            }
            SubtitleChoice::Sidecar(_) | SubtitleChoice::Auto if self.player.has_sidecar() => {
                Captions::Sidecar
            }
            _ => tracks
                .first()
                .map_or(Captions::Off, |track| Captions::Track(track.index)),
        };
        if self.selected_caption != selected {
            self.player.set_forward_skip(None);
        }
        self.selected_caption = selected;
        self.player.captions = if self.playback.captions {
            selected
        } else {
            Captions::Off
        };
        if (self.playback.captions || self.sidebar.subtitles_open() || self.playback.condense)
            && matches!(selected, Captions::Track(_))
        {
            self.player.read_transcript();
        }
    }

    fn subtitle_track(&self) -> Option<subtitle_generation::Track> {
        let info = self.player.info.as_ref()?;
        let external_audio = self.player.active_external_audio_path().map(Path::to_owned);
        (info.current_audio.is_some() || external_audio.is_some()).then_some(
            subtitle_generation::Track {
                video: info.current_video,
                audio: info.current_audio,
                external_audio,
            },
        )
    }

    fn generate_subtitles(&mut self, ctx: &egui::Context, model: subtitle_generation::Model) {
        if self.subtitle_work_pending() {
            return;
        }
        let Some((path, track)) = self.path.clone().zip(self.subtitle_track()) else {
            return;
        };
        self.subtitle_optimization = None;
        self.player.notice = None;
        match subtitle_generation::Job::start(
            path,
            track,
            model,
            self.media_generation,
            ctx.clone(),
        ) {
            Ok(job) => self.subtitle_job = Some(job),
            Err(err) => self.player.notice = Some(format!("{err:#}")),
        }
    }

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

    fn optimize_subtitles(&mut self, ctx: &egui::Context) {
        if self.subtitle_work_pending() || self.player.captions_loading() {
            return;
        }
        let Some(video) = self.path.clone() else {
            return;
        };
        let track = self.selected_caption;
        let Some(original) =
            self.learning
                .media
                .original_subtitles
                .clone()
                .or_else(|| match track {
                    Captions::Track(id) => Some(OriginalSubtitles::Embedded(id)),
                    Captions::Sidecar => self
                        .player
                        .sidecar_path()
                        .map(|path| OriginalSubtitles::Sidecar(path.to_owned())),
                    Captions::Off => None,
                })
        else {
            return;
        };
        self.player.notice = None;
        self.subtitle_optimization = Some(
            match subtitle_optimization::Job::start(
                video,
                self.player.cues(track).to_vec(),
                original,
                ctx.clone(),
            ) {
                Ok(job) => SubtitleOptimization::Running(job),
                Err(err) => {
                    self.player.notice = Some(format!("Optimizing subtitles · {err:#}"));
                    SubtitleOptimization::finished(ctx, "Could not optimize subtitles", None)
                }
            },
        );
        ctx.request_repaint();
    }

    fn poll_subtitle_optimization(&mut self, ctx: &egui::Context) {
        let Some(state) = self.subtitle_optimization.take() else {
            return;
        };
        self.subtitle_optimization = match state {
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
                    self.player.notice = Some(format!("Optimizing subtitles · {err:#}"));
                    SubtitleOptimization::finished(ctx, "Could not optimize subtitles", None)
                }
            }),
            SubtitleOptimization::Loading(path) if !self.player.captions_loading() => {
                Some(if self.player.sidecar_path() == Some(path.as_path()) {
                    SubtitleOptimization::finished(ctx, "Optimizing subtitles · 100%", Some(100))
                } else {
                    SubtitleOptimization::finished(ctx, "Could not load optimized subtitles", None)
                })
            }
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
        match self.learning.media.original_subtitles.clone() {
            Some(OriginalSubtitles::Sidecar(path)) => {
                self.load_subtitle_file(path, self.playback.captions, None);
            }
            Some(OriginalSubtitles::Embedded(id)) => {
                if self
                    .player
                    .info
                    .as_ref()
                    .is_some_and(|info| info.captions.iter().any(|track| track.index == id))
                {
                    self.learning.media.original_subtitles = None;
                    self.learning_action(ctx, Learn::Track(Captions::Track(id)));
                } else {
                    self.player.notice = Some("The original subtitle track is unavailable.".into());
                }
            }
            None => {}
        }
    }

    fn poll_subtitle_job(&mut self) {
        let Some(job) = &mut self.subtitle_job else {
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
        let job = self.subtitle_job.take().unwrap();
        match result {
            Ok(Some(path))
                if job.media_generation == self.media_generation
                    && self.subtitle_track().as_ref() == Some(&job.track) =>
            {
                self.load_subtitle_file(path, true, None);
            }
            Ok(_) => {}
            Err(err) => self.player.notice = Some(format!("Subtitle generation · {err:#}")),
        }
    }

    fn paint_subtitle_progress(&self, ui: &egui::Ui, rect: Rect, controls: bool) -> bool {
        let (label, percent) = if let Some(optimization) = &self.subtitle_optimization {
            optimization.overlay()
        } else {
            let Some(job) = self
                .subtitle_job
                .as_ref()
                .filter(|job| job.media_generation == self.media_generation)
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
        let Some(path) = self.requested_audio.as_deref() else {
            return;
        };
        if self.player.active_external_audio_path() == Some(path) {
            self.learning.media.external_audio = self.requested_audio.take();
            self.save_media_preferences();
        } else if self.player.external_audio_path() != Some(path) || self.player.error.is_some() {
            self.requested_audio = None;
        }
    }

    fn sync_repeat(&mut self) {
        let repeat = self
            .learning
            .cue_loop
            .or_else(|| self.learning.ab.then(|| self.learning.range()).flatten());
        self.player.set_repeat(repeat);
    }

    fn toggle_transcript(&mut self, ctx: &egui::Context) {
        if self.sidebar.subtitles_open() {
            self.sidebar.toggle_open();
        } else {
            if self.fullscreen {
                self.fullscreen(ctx, false);
            }
            self.sidebar.open_subtitles();
            self.learning.clear_follow();
            self.update_captions();
        }
        ctx.request_repaint();
    }

    fn seek_to(&mut self, time: f64) {
        self.seek(time, false);
    }

    fn seek(&mut self, time: f64, manual: bool) {
        self.condense_preroll = false;
        self.wheel_seek = None;
        self.preview.cancel();
        if self
            .player
            .repeat()
            .is_some_and(|range| time < range.start || time >= range.end)
        {
            self.learning.ab = false;
            self.learning.cue_loop = None;
            self.sync_repeat();
        }
        if manual {
            self.player.seek_manual(time);
        } else {
            self.player.seek(time);
        }
        self.learning.clear_follow();
        self.mpris_seeked = true;
        self.save_history(false);
    }

    fn learning_action(&mut self, ctx: &egui::Context, command: Learn) {
        if !self.player.has_source() {
            return;
        }
        let position = self.player.position();
        let position = match command {
            Learn::CueStart if self.learning.media.a.is_some() => position,
            Learn::CueEnd if self.learning.media.b.is_some() => position,
            Learn::CueStart | Learn::CueEnd => {
                let cues = self.player.cues(self.selected_caption);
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
                let cues = self.player.cues(self.selected_caption);
                if self.player.has_text_cues(self.selected_caption)
                    && let Some(cue) = cues.get(index)
                    && let Some(video) = &self.path
                {
                    self.translator.request(
                        ctx,
                        video,
                        &self.sidebar.db,
                        cue.text.clone(),
                        TranslationSurface::Sidebar,
                        target,
                    );
                }
            }
            Learn::DismissTranslation => self.translator.clear(),
            Learn::Edit(index) => {
                if !self.subtitle_work_pending()
                    && !self.player.captions_loading()
                    && self.player.has_text_cues(self.selected_caption)
                    && let Some(editor) =
                        subtitle_editor::Editor::new(&self.player, self.selected_caption, index)
                {
                    self.subtitle_editor = Some(editor);
                    if self.player.is_playing() {
                        self.player.play_pause();
                    }
                }
            }
            Learn::Visible => {
                self.playback.captions = !self.playback.captions;
            }
            Learn::Track(track) => {
                self.translator.clear();
                if self.selected_caption != track {
                    self.track_translation = None;
                    self.variants = Default::default();
                    self.learning.media.original_subtitles = None;
                    if self
                        .subtitle_optimization
                        .take()
                        .is_some_and(|state| state.in_progress())
                    {
                        self.requested_caption = None;
                    }
                }
                self.learning.media.subtitles = match track {
                    Captions::Track(id) => SubtitleChoice::Embedded(id),
                    Captions::Sidecar => {
                        SubtitleChoice::Sidecar(self.player.sidecar_path().map(Path::to_owned))
                    }
                    Captions::Off => SubtitleChoice::Auto,
                };
                self.learning.cue_loop = None;
                self.learning.clear_follow();
                self.sync_repeat();
                self.save_media_preferences();
            }
            Learn::CueStart | Learn::CueEnd => {
                let start = matches!(command, Learn::CueStart);
                if self.learning.toggle_cue_mark(start, position) {
                    self.sync_repeat();
                    if let Some(range) = self.learning.range() {
                        self.seek_to(range.start);
                        if !self.player.is_playing() {
                            self.toggle_playback();
                        }
                    }
                    self.save_media_preferences();
                } else {
                    self.player.notice = Some("Choose A before B".into());
                }
            }
            Learn::PlayPause => {
                if !self.learning.ab
                    && let Some(range) = self.learning.range()
                {
                    self.learning.ab = true;
                    self.learning.cue_loop = None;
                    self.sync_repeat();
                    self.seek_to(range.start);
                    if !self.player.is_playing() {
                        self.toggle_playback();
                    }
                } else {
                    self.toggle_playback();
                }
            }
            Learn::Start => {
                self.learning.media.a = Some(position);
                if self.learning.range().is_none() {
                    self.learning.media.b = None;
                    self.learning.ab = false;
                }
                self.learning.cue_loop = None;
                self.sync_repeat();
                self.save_media_preferences();
            }
            Learn::End => {
                if let Some(range) = self
                    .learning
                    .media
                    .a
                    .and_then(|start| Repeat::new(start, position))
                {
                    self.learning.media.b = Some(position);
                    self.learning.ab = true;
                    self.learning.cue_loop = None;
                    self.sync_repeat();
                    self.seek_to(range.start);
                    self.save_media_preferences();
                }
            }
            Learn::Toggle => {
                if let Some(range) = self.learning.range() {
                    self.learning.ab = !self.learning.ab;
                    self.learning.cue_loop = None;
                    self.sync_repeat();
                    if self.learning.ab && (position < range.start || position >= range.end) {
                        self.seek_to(range.start);
                    }
                }
            }
            Learn::Reset => {
                self.learning.media.a = None;
                self.learning.media.b = None;
                self.learning.ab = false;
                self.learning.cue_loop = None;
                self.sync_repeat();
                self.save_media_preferences();
            }
            Learn::CueLoop if self.learning.cue_loop.is_some() => {
                self.learning.cue_loop = None;
                self.sync_repeat();
            }
            Learn::Go(_)
            | Learn::Previous
            | Learn::Next
            | Learn::Replay
            | Learn::CueLoop
            | Learn::RepeatLine(_) => {
                let cues = self.player.cues(self.selected_caption);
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
                    .player
                    .duration()
                    .map_or(cue.end, |duration| cue.end.min(duration));
                let range = Repeat::new(time, end);
                let start_loop = matches!(command, Learn::CueLoop | Learn::RepeatLine(_));
                let loop_line = start_loop || self.learning.cue_loop.is_some();
                if loop_line {
                    self.learning.ab = false;
                    self.learning.cue_loop = range;
                    self.sync_repeat();
                }
                self.learning.select_row(index);
                if start_loop || matches!(command, Learn::Replay) {
                    if !loop_line {
                        self.learning.ab = false;
                        self.sync_repeat();
                    }
                    self.player.play_from(time);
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

    fn save_history(&mut self, include_cover: bool) {
        if self.history_forgotten || self.player.error.is_some() || self.player.info.is_none() {
            return;
        }
        let Some(path) = &self.path else { return };
        if !self.history_saved
            && self.picture.is_none()
            && self
                .player
                .info
                .as_ref()
                .is_some_and(|info| info.current_video.is_some())
        {
            return;
        }
        let cover = if include_cover && !self.history_cover {
            self.cover_attempt = Instant::now();
            self.picture
                .as_ref()
                .and_then(|picture| preview::thumbnail(picture))
                .filter(preview::has_detail)
                .map(|image| preview::encode(&image))
                .or_else(|| self.storyboard.as_mut()?.cover())
        } else {
            None
        };
        self.history_cover |= cover.is_some();
        self.sidebar.save(
            path,
            self.wheel_seek
                .as_ref()
                .map_or_else(|| self.player.position(), |seek| seek.target),
            self.player.duration(),
            self.wheel_seek.is_none() && self.player.ended(),
            cover.as_deref(),
        );
        self.history_saved = true;
        self.saved_at = Instant::now();
    }

    fn load_files(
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
            self.sidebar.add_favorites(&files);
            return;
        }
        match self.sidebar.enqueue(&files) {
            Ok(queue) => {
                if destination.is_none() {
                    self.open(ctx, files.remove(0), None, queue, false);
                }
            }
            Err(err) => self.sidebar.error = Some(format!("{err:#}")),
        }
    }

    fn picker(&mut self, ctx: &egui::Context, kind: Picker) {
        if self.dialog.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        self.dialog = Some(PendingPicker {
            kind,
            result: rx,
            media_generation: matches!(kind, Picker::Audio | Picker::Captions)
                .then_some(self.media_generation),
        });
        std::thread::spawn(move || {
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

    fn fullscreen(&mut self, ctx: &egui::Context, active: bool) {
        self.fullscreen = active;
        self.last_input = Instant::now();
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(active));
    }

    fn toggle_playback(&mut self) {
        self.player.play_pause();
        if self.player.is_playing() {
            self.learning.clear_follow();
            self.stopped = false;
            self.clock.elapsed = None;
        }
        self.playback_cue = Some(PlaybackCue::new(self.player.is_playing()));
        if !self.player.is_playing() {
            self.save_history(true);
        }
    }

    fn playlist_step(&mut self, ctx: &egui::Context, forward: bool, paused: bool) {
        let Some(queue) = self.queued else {
            return;
        };
        let stopped = self.stopped || self.player.ended();
        match self.sidebar.adjacent(queue, forward) {
            Ok(Some((path, item))) => {
                self.open(ctx, path, None, Some(item), paused);
                self.stopped = stopped && paused;
            }
            Ok(None) => {}
            Err(err) => self.sidebar.error = Some(format!("{err:#}")),
        }
    }

    fn handle_media_controls(&mut self, ctx: &egui::Context) {
        use mpris::Command;
        for _ in 0..32 {
            let Ok(command) = self.media_controls.commands.try_recv() else {
                break;
            };
            let playing = self.player.is_playing();
            let loaded = self.player.has_source();
            let playable = loaded && self.player.error.is_none();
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
                Command::Stop if loaded && !self.stopped => {
                    if playing {
                        self.toggle_playback();
                    }
                    self.stopped = true;
                    self.seek_to(0.0);
                }
                Command::Seek(offset) if playable && self.player.info.is_some() => {
                    let target = (self.player.position() + offset).max(0.0);
                    if self.player.duration().is_some_and(|end| target > end) {
                        self.playlist_step(ctx, true, !playing);
                    } else {
                        self.seek_to(target);
                    }
                }
                Command::SetPosition(id, time)
                    if playable
                        && self.player.info.is_some()
                        && id.as_str() == mpris::track_id(self.media_generation).as_str()
                        && time >= 0.0
                        && self.player.duration().is_none_or(|end| time <= end) =>
                {
                    self.seek_to(time);
                }
                Command::Open(path) if readable_file(&path) && !is_caption(&path) => {
                    self.open(ctx, path, None, None, false);
                }
                Command::Rate(rate, reply) => {
                    if self.player.rate() != rate {
                        self.player.set_rate(rate);
                    }
                    self.publish_media_controls();
                    let _ = reply.try_send(());
                }
                Command::Volume(volume, reply) => {
                    self.player.set_volume(volume as f32);
                    self.publish_media_controls();
                    let _ = reply.try_send(());
                }
                _ => {}
            }
        }
        if !self.media_controls.commands.is_empty() {
            ctx.request_repaint();
        }
    }

    fn publish_media_controls(&mut self) {
        let (next, previous) = self
            .sidebar
            .queue_availability(self.queued)
            .unwrap_or_default();
        let can_play = self.player.has_source() && self.player.error.is_none();
        let status = if !can_play || self.player.ended() || self.stopped {
            mpris::Status::Stopped
        } else if self.player.is_playing() {
            mpris::Status::Playing
        } else {
            mpris::Status::Paused
        };
        self.media_controls.update(
            self.path
                .as_deref()
                .map(|path| (self.media_generation, path, self.title.as_str())),
            self.player.duration(),
            mpris::Playback {
                status,
                position: self.player.position(),
                advancing: status == mpris::Status::Playing && !self.player.is_loading(),
                rate: self.player.rate(),
                volume: if self.player.muted {
                    0.0
                } else {
                    f64::from(self.player.volume)
                },
                next,
                previous,
                can_seek: can_play && self.player.info.is_some(),
                can_play,
            },
            std::mem::take(&mut self.mpris_seeked),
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
            if self.player.has_source() && ui.button("File Information").clicked() {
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
        let Some((editor, video)) = self.subtitle_editor.as_mut().zip(self.path.as_deref()) else {
            return;
        };
        match editor.show(ctx, video, &self.player) {
            Some(subtitle_editor::Outcome::Saved(path)) => {
                self.subtitle_editor = None;
                self.load_subtitle_file(
                    path,
                    self.playback.captions,
                    self.learning.media.original_subtitles.clone(),
                );
            }
            Some(subtitle_editor::Outcome::Close) => self.subtitle_editor = None,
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
        let mut hardware_acceleration = self.hardware_acceleration;
        let prior_decoder = self.decoder;
        if dialogs::show(
            dialog,
            ctx,
            video,
            self.path.as_deref(),
            &self.player,
            self.picture.as_deref(),
            dialogs::Inputs {
                mouse: &mut self.mouse,
                clock_size: &mut self.playback.time.clock_size,
                translation_enabled: &mut self.playback.translation_enabled,
                network_previews: &mut self.playback.network_previews,
                decoder: &mut self.decoder,
                nodes: &self.nodes,
                hardware_acceleration: &mut hardware_acceleration,
                software_rendering: self.software_rendering,
                clock: &mut self.clock,
            },
        ) {
            self.video_dialog = None;
        }
        if prior_decoder != self.decoder {
            if let Err(err) = self.sidebar.db.save_decoder(self.decoder) {
                self.sidebar.error = Some(err.to_string());
            }
            self.apply_decoder();
        }
        if self.mouse != prior
            && let Err(err) = self.sidebar.db.save_mouse_settings(self.mouse)
        {
            self.sidebar.error = Some(format!("Saving mouse settings · {err:#}"));
        }
        if translation_enabled && !self.playback.translation_enabled {
            self.translator.clear();
            self.translator.stop();
        }
        if network_previews != self.playback.network_previews && self.network_file {
            self.storyboard = None;
        }
        if network_previews != self.playback.network_previews
            || self.playback.time.clock_size != clock_size
            || self.playback.translation_enabled != translation_enabled
        {
            self.save_playback_preferences();
        }
        if self.hardware_acceleration != hardware_acceleration {
            match self
                .sidebar
                .db
                .save_hardware_acceleration(hardware_acceleration)
            {
                Ok(()) => self.hardware_acceleration = hardware_acceleration,
                Err(err) => {
                    self.sidebar.error = Some(format!("Saving graphics settings · {err:#}"))
                }
            }
        }
    }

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
                        .is_some_and(|generation| generation != self.media_generation);
                    self.dialog = None;
                    if stale {
                        if !files.is_empty() {
                            self.player.notice =
                                Some("The video changed before a file was selected".into());
                        }
                    } else if matches!(kind, Picker::Audio) {
                        if let Some(path) = files.into_iter().next() {
                            let path = path.canonicalize().unwrap_or(path);
                            self.requested_audio = Some(path.clone());
                            self.player.select_external_audio(Some(path));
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
            let (_, panel) = Layout::regions(ctx.content_rect(), self.sidebar.open);
            let destination = self.sidebar.drop_tab().filter(|_| {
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
        let was_playing = self.player.is_playing();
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
            self.player.set_forward_skip(None);
        }
        if std::mem::take(&mut self.renderer.lock().unwrap().retry_upload) {
            self.picture = None;
            self.player
                .configure_decoder(self.decoder.mode, self.decoder.node, false, None);
        }
        if let Some(picture) = self.player.tick() {
            self.picture = Some(Arc::new(picture.picture));
            self.serial = self.serial.wrapping_add(1);
        }
        if let (Some(file), Some(info)) = (&self.path, &self.player.info)
            && let (Some(track), Some(duration)) = (info.current_video, info.duration)
            && self
                .storyboard
                .as_ref()
                .is_none_or(|board| board.track() != track)
        {
            self.storyboard = Some(storyboard::Storyboard::start(
                file.clone(),
                track,
                info.start,
                duration,
                !self.network_file || self.playback.network_previews,
                ctx.clone(),
            ));
        }
        if self.player.take_forward_seeked() {
            self.condense_preroll = self.player.is_loading();
            self.preview.cancel();
            self.learning.clear_follow();
            self.mpris_seeked = true;
        } else if !self.player.is_loading() {
            self.condense_preroll = false;
        }
        self.update_external_audio();
        self.poll_subtitle_job();
        self.translator.poll(ctx);
        if let Err(error) = self.variants.poll(ctx) {
            self.player.notice = Some(format!("Subtitle variant · {error:#}"));
        }
        if self.learning.media.study {
            study::warm_dictionary();
        }
        if let (Some(job), Some(video)) = (&mut self.track_translation, &self.path) {
            match job.poll(ctx, video, &self.sidebar.db) {
                Ok(Some(path)) if job.show_generated_track() => {
                    let original = job.original.clone();
                    self.variants.track_finished(job.engine);
                    let variants = std::mem::take(&mut self.variants);
                    self.load_subtitle_file(path, true, Some(original));
                    self.variants = variants;
                }
                Ok(Some(_)) => self.track_translation = None,
                Err(error) => {
                    self.player.notice = Some(format!("Track translation · {error:#}"));
                    job.pause();
                }
                Ok(None) => {}
            }
        }
        if self.clock.tick(
            ctx,
            self.playback.time.show_clock && self.player.has_source(),
        ) {
            if self.player.is_playing() {
                self.toggle_playback();
            }
        } else if self.player.is_playing() {
            self.clock.elapsed = None;
        }
        self.update_captions();
        self.poll_subtitle_optimization(ctx);
        self.condense_playback(ctx);
        self.save_playback_preferences();
        if !self.history_saved
            || (self.picture.is_some()
                && !self.history_cover
                && self.cover_attempt.elapsed() >= Duration::from_millis(600))
            || (was_playing && !self.player.is_playing())
            || (self.player.is_playing() && self.saved_at.elapsed() >= Duration::from_secs(5))
        {
            self.save_history(true);
        }
        if was_playing
            && self.player.ended()
            && self.wheel_seek.is_none()
            && self.clock.elapsed.is_none()
        {
            if self.playback.loop_video {
                self.player.play_from(0.0);
                self.learning.clear_follow();
            } else {
                self.playlist_step(ctx, true, false);
            }
        }
        self.publish_media_controls();
        if let Some(delay) = self.player.repaint_after() {
            ctx.request_repaint_after(delay);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.library_startup.is_some() {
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
        let aspect = self.picture_aspect();
        let show_panel = self.layout.update(
            &ctx,
            frame.winit_window().map(Arc::as_ref),
            workspace.size(),
            self.sidebar.open,
            aspect,
            self.fullscreen,
        );
        let (screen, panel) = Layout::regions(workspace, show_panel);
        if let Some(panel) = panel {
            let mut drop_hovered = false;
            if self.sidebar.drop_tab().is_some()
                && ui.input(|input| !input.raw.hovered_files.is_empty())
            {
                drop_hovered = self
                    .layout
                    .pointer(&ctx)
                    .is_some_and(|point| panel.contains(point));
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            let can_edit_captions =
                !self.subtitle_work_pending() && !self.player.captions_loading();
            if let Some(action) = self.sidebar.show(
                ui,
                panel,
                self.path.as_deref().map(|path| (path, self.queued)),
                self.playback.time,
                drop_hovered,
                |ui| {
                    self.learning.show(
                        ui,
                        &self.player,
                        (
                            self.selected_caption,
                            self.track_translation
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
                        .then_some(&self.translator),
                    )
                },
            ) {
                match action {
                    Action::Open(path, queue) => self.open(&ctx, path, None, queue, false),
                    Action::AddFiles => self.picker(&ctx, Picker::Playlist),
                    Action::Forget(path) if self.path.as_ref() == Some(&path) => {
                        self.history_forgotten = true
                    }
                    Action::Forget(_) => {}
                    Action::ForgetAll => self.history_forgotten = true,
                    Action::Subtitle(command) => self.learning_action(&ctx, command),
                    Action::Time(action) => self.time_action(&ctx, action),
                }
            }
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

        let show_chrome = !self.player.is_playing()
            || (self.player.is_loading() && !self.condense_preroll)
            || self.menu.is_some()
            || matches!(self.video_dialog, Some(dialogs::Dialog::Alarm))
            || self.drag.is_some()
            || self.volume_open
            || self.last_input.elapsed() < Duration::from_millis(2700)
            || pointer
                .is_some_and(|p| screen.contains(p) && p.y > screen.bottom() - SEEK_OFFSET - 16.0);
        let show_controls =
            show_chrome || (self.learning.media.study && self.playback.keep_study_controls);
        if !show_chrome && self.fullscreen {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        ui.painter().rect_filled(screen, 0.0, Color32::BLACK);
        let video_rect = aspect.map(|aspect| {
            Rect::from_center_size(screen.center(), layout::fit_size(screen.size(), aspect))
        });
        if let Some(picture) = &self.picture
            && let Some(rect) = video_rect
        {
            video::paint(
                ui.painter(),
                rect,
                self.renderer.clone(),
                picture.clone(),
                self.serial,
            );
        }

        if self.show_stats && self.player.has_source() {
            let mut text = self.player.diagnostics();
            if let Some(node) = self.player.info.as_ref().and_then(|i| i.device) {
                #[cfg(feature = "vaapi")]
                let direct = self.picture.as_ref().is_some_and(|p| p.dma.is_some());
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
        if !self.player.has_source() {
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
                        self.playback_cue = None;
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

        let position = self.player.position();
        let gpu_error = self.renderer.lock().unwrap().error.clone();
        if let Some(err) = self.player.error.as_ref().or(gpu_error.as_ref()) {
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
        } else if self.player.is_loading() && self.picture.is_none() {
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
            if let Some(notice) = &self.player.notice {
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
                self.player.duration().map(|duration| (duration, position)),
                &mut self.clock_drag,
                &mut self.learning.media.clock,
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
            && self.subtitle_editor.is_none()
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
            self.preview.cancel();
        }
        if let Some(menu) = self.menu {
            self.settings(&ctx, screen, menu);
        }
        if self
            .playback_cue
            .as_ref()
            .is_some_and(|cue| !cue.paint(ui, screen))
        {
            self.playback_cue = None;
        }
        self.show_video_dialog(&ctx, screen);
        self.show_subtitle_editor(&ctx);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.translator.stop();
        if let Some(job) = self.subtitle_job.take() {
            job.stop();
        }
        self.finish_overlay_drag();
        self.save_playback_preferences();
        self.save_history(true);
        if let Some(gl) = gl {
            self.renderer.lock().unwrap().destroy(gl);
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
