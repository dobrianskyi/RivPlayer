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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Settings,
    Speed,
    Time,
    Video,
    Audio,
    Subtitles,
    SubtitleLanguage,
    Study,
    Frequency,
}

#[derive(Clone, Copy)]
enum RowAction {
    Menu(Menu),
    Settings(dialogs::SettingsTab),
    Speed(f64),
    ToggleLoopVideo,
    ToggleAbControls,
    Time(TimeAction),
    Video(u32),
    Audio(u32),
    ActiveExternalAudio,
    OpenAudio,
    RemoveExternalAudio,
    ToggleCaptionVisibility,
    ToggleAutoScroll,
    Captions(Captions),
    OpenCaptions,
    OptimizeSubtitles,
    RestoreSubtitles,
    GenerateSubtitles(subtitle_generation::Model),
    CancelSubtitles,
    ToggleCondense,
    StudyMode,
    Dual,
    Grammar,
    FrequencyColors,
    FrequencyLegend,
    AnalyzeFrequency,
    FrequencyInfo(Color32),
    KeepStudyControls,
    TranslateTrack(TranslationEngine),
    VoiceBoost,
}

struct Row {
    label: String,
    value: String,
    action: RowAction,
    active: bool,
}

impl Row {
    fn toggle(label: &str, enabled: bool, action: RowAction) -> Self {
        Self {
            label: label.into(),
            value: if enabled { "On" } else { "Off" }.into(),
            action,
            active: false,
        }
    }

    fn page(label: &str, value: String, menu: Menu) -> Self {
        Self {
            label: label.into(),
            value,
            action: RowAction::Menu(menu),
            active: false,
        }
    }

    fn choice(label: String, active: bool, action: RowAction) -> Self {
        Self {
            label,
            value: String::new(),
            action,
            active,
        }
    }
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

struct BitmapOverlay {
    frame: Arc<BitmapFrame>,
    textures: Vec<(Rect, egui::TextureHandle)>,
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

    fn condense_playback(&mut self, ctx: &egui::Context) {
        if !self.playback.condense
            || !self.player.is_playing()
            || self.player.is_loading()
            || self.player.error.is_some()
            || self.player.repeat().is_some()
            || self.player.captions_loading()
            || self.player.forward_skip_pending()
            || self.drag.is_some()
            || self.wheel_seek.is_some()
        {
            return;
        }
        let position = self.player.position();
        let cues = self.player.cues(self.selected_caption);
        let start = self
            .player
            .cue_start(self.selected_caption, position)
            .min(cues.len());
        let cues = &cues[start.saturating_sub(1)..];
        match learning::condensed_position(cues, position) {
            Some(CondensedPosition::PlayUntil(end)) => {
                let rate = self.player.rate();
                let latest = position + FORWARD_SKIP_LEAD * rate;
                if let Some(skip) = learning::next_condensed_skip(cues, end, latest)
                    && self.player.duration().is_none_or(|end| skip.target() < end)
                {
                    self.player.set_forward_skip(Some(skip));
                    ctx.request_repaint();
                    return;
                }
                let remaining = (end - position) / rate;
                if remaining < 0.04 {
                    ctx.request_repaint_after(Duration::from_secs_f64(remaining.max(0.002)));
                }
            }
            Some(CondensedPosition::JumpTo(start))
                if self.player.duration().is_none_or(|end| start < end) =>
            {
                self.seek_to(start);
                self.condense_preroll = true;
            }
            Some(CondensedPosition::JumpTo(_) | CondensedPosition::End) => {
                self.player.finish();
                self.mpris_seeked = true;
            }
            None => {}
        }
    }

    fn queue_wheel_seek(&mut self, ctx: &egui::Context, steps: f32) {
        let now = Instant::now();
        let seek = self.wheel_seek.get_or_insert_with(|| WheelSeek {
            target: self.player.position(),
            started: now,
            due: now,
        });
        seek.target = (seek.target + f64::from(steps) * f64::from(self.mouse.wheel_seconds))
            .clamp(0.0, self.player.duration().unwrap_or(f64::MAX));
        seek.due = (now + WHEEL_SETTLE).min(seek.started + WHEEL_MAX_WAIT);
        self.preview.cancel();
        ctx.request_repaint();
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

    fn keyboard(&mut self, ctx: &egui::Context) {
        if self.sidebar.editing() || self.video_dialog.is_some() || self.subtitle_editor.is_some() {
            return;
        }
        let pressed = |key| ctx.input(|i| i.key_pressed(key));
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::O)) {
            self.picker(ctx, Picker::Media);
        }
        if pressed(Key::Escape) {
            if self.menu.take().is_none() && self.fullscreen {
                self.fullscreen(ctx, false);
            }
            return;
        }
        if self.menu.is_some() || self.dialog.is_some() || !self.player.has_source() {
            return;
        }
        let shortcut = |key, modifiers| ctx.input_mut(|input| input.consume_key(modifiers, key));
        if shortcut(Key::C, egui::Modifiers::SHIFT) {
            self.toggle_transcript(ctx);
            return;
        }
        for (modifiers, key, action) in [
            (egui::Modifiers::SHIFT, Key::ArrowLeft, Learn::Previous),
            (egui::Modifiers::SHIFT, Key::ArrowRight, Learn::Next),
            (egui::Modifiers::SHIFT, Key::ArrowDown, Learn::Replay),
            (egui::Modifiers::SHIFT, Key::ArrowUp, Learn::CueLoop),
            (egui::Modifiers::SHIFT, Key::R, Learn::Reset),
            (egui::Modifiers::SHIFT, Key::L, Learn::Toggle),
            (egui::Modifiers::NONE, Key::OpenBracket, Learn::Start),
            (egui::Modifiers::NONE, Key::CloseBracket, Learn::End),
        ] {
            if shortcut(key, modifiers) {
                self.learning_action(ctx, action);
                return;
            }
        }
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Space))
            || pressed(Key::K)
        {
            self.toggle_playback();
        }
        if pressed(Key::M) {
            self.player.toggle_mute();
        }
        if shortcut(Key::I, egui::Modifiers::NONE) {
            self.show_stats = !self.show_stats;
        }
        if pressed(Key::C) {
            self.learning_action(ctx, Learn::Visible);
        }
        if pressed(Key::F) {
            self.fullscreen(ctx, !self.fullscreen);
        }
        let position = self.player.position();
        for (key, delta) in [
            (Key::ArrowLeft, -5.0),
            (Key::ArrowRight, 5.0),
            (Key::J, -10.0),
            (Key::L, 10.0),
        ] {
            if pressed(key) {
                self.seek(position + delta, true);
            }
        }
        for (key, delta) in [(Key::ArrowDown, -VOLUME_STEP), (Key::ArrowUp, VOLUME_STEP)] {
            if pressed(key) {
                self.player
                    .set_volume(((self.player.volume * 100.0).round() + delta) / 100.0);
            }
        }
        if let Some(duration) = self.player.duration() {
            for (i, key) in [
                Key::Num0,
                Key::Num1,
                Key::Num2,
                Key::Num3,
                Key::Num4,
                Key::Num5,
                Key::Num6,
                Key::Num7,
                Key::Num8,
                Key::Num9,
            ]
            .into_iter()
            .enumerate()
            {
                if pressed(key) {
                    self.seek(duration * i as f64 / 10.0, true);
                }
            }
        }
    }

    fn paint_captions(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        video_rect: Option<Rect>,
        controls: bool,
        time: f64,
    ) {
        let placement = &mut self.learning.media.caption;
        let scale = placement.scale();
        if let Some(frame) = self.player.bitmap_at(time)
            && let Some(video_rect) = video_rect
        {
            if self
                .bitmap_captions
                .as_ref()
                .is_none_or(|cache| !Arc::ptr_eq(&cache.frame, &frame))
            {
                self.bitmap_captions = Some(BitmapOverlay {
                    textures: bitmap_textures(ui, &frame),
                    frame,
                });
            }
            let textures = &self.bitmap_captions.as_ref().unwrap().textures;
            if textures.is_empty() {
                return;
            }
            let bounds = textures
                .iter()
                .fold(Rect::NOTHING, |area, (r, _)| area.union(*r));
            let position = |p: Pos2| video_rect.min + p.to_vec2() * video_rect.size();
            let natural = Rect::from_min_max(position(bounds.min), position(bounds.max));
            let scale = scale
                .min(video_rect.width() / natural.width())
                .min(video_rect.height() / natural.height());
            let size = natural.size() * scale;
            let left = (natural.center().x - size.x * 0.5).clamp(
                video_rect.left(),
                (video_rect.right() - size.x).max(video_rect.left()),
            );
            let top = (natural.bottom() - size.y).max(video_rect.top());
            let default = Rect::from_min_size(pos2(left, top), size);
            let shift = if controls {
                (default.bottom() - rect.bottom() + SEEK_OFFSET + 35.0)
                    .clamp(0.0, (default.top() - video_rect.top()).max(0.0))
            } else {
                0.0
            };
            let placed = self.caption_drag.place(
                ui,
                "captions-overlay",
                default.translate(vec2(0.0, -shift)),
                overlays::drag_area(video_rect),
                placement,
            );
            let painter = ui.painter().with_clip_rect(video_rect);
            let position = |p: Pos2| placed.min + (position(p) - natural.min) * scale;
            for (bounds, texture) in textures {
                painter.image(
                    texture.id(),
                    Rect::from_min_max(position(bounds.min), position(bounds.max)),
                    Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                    WHITE,
                );
            }
            self.variants.retain_current_cue(None);
            return;
        }
        self.bitmap_captions = None;
        let mut toggle = None;
        let text = if self.learning.media.study && self.player.captions != Captions::Off {
            let job = self
                .track_translation
                .as_ref()
                .filter(|job| job.show_generated_track());
            let cues = job.map_or_else(
                || self.player.cues(self.player.captions),
                |j| j.display.as_slice(),
            );
            let track_engine = if self.player.captions == Captions::Sidecar {
                self.player
                    .sidecar_path()
                    .and_then(TranslationEngine::from_path)
            } else {
                None
            };
            let until = cues.partition_point(|cue| cue.start <= time);
            let mut active = Vec::new();
            let mut toggle_line = 0;
            let from = if job.is_none() {
                self.player.cue_start(self.player.captions, time).min(until)
            } else {
                0
            };
            for (index, cue) in cues[..until]
                .iter()
                .enumerate()
                .skip(from)
                .filter(|(_, cue)| cue.end > time)
            {
                let (english, russian) = study::lines(&cue.text);
                active.push(cue.text.clone());
                if english.is_empty() {
                    continue;
                }
                let key = cue_variants::CueKey {
                    start: cue.start.to_bits(),
                    english,
                };
                toggle_line = active.len() - 1;
                toggle = Some(cue_variants::Toggle {
                    key,
                    baseline: job.map_or(track_engine, |j| j.translated_engine(index)),
                    has_russian: !russian.is_empty(),
                });
            }
            self.variants
                .retain_current_cue(toggle.as_ref().map(|cue| &cue.key));
            if let Some(cue) = &toggle
                && let Some(ru) = self.variants.selected(&cue.key)
            {
                active[toggle_line] = format!("{}\n{ru}", cue.key.english);
            }
            if active.is_empty() {
                self.player.caption_at(time)
            } else {
                Some(active.join("\n"))
            }
        } else {
            self.variants.retain_current_cue(None);
            self.player.caption_at(time)
        };
        let text = match text {
            Some(text) => text,
            None if self.learning.media.study
                && self.playback.captions
                && (self.learning.media.a.is_some() || self.learning.media.b.is_some()) =>
            {
                String::new()
            }
            None => return,
        };
        let size = (rect.height() * 0.048).clamp(16.0, 40.0) * scale;
        if self.learning.media.study {
            if let Some(action) = study::paint(
                &mut self.caption_words,
                ui,
                rect,
                caption_bottom(rect, controls),
                size,
                &text,
                self.playback.dual,
                self.playback.grammar,
                self.learning.media.frequency_colors,
                !self.learning.media.hide_frequency_legend,
                self.learning.cue_loop.is_some(),
                self.learning.media.a.is_some(),
                self.learning.media.b.is_some(),
                self.player.is_playing() && (self.learning.ab || self.learning.range().is_none()),
                self.player.rate(),
                toggle
                    .as_ref()
                    .filter(|cue| self.variants.can_switch(cue))
                    .map(|cue| self.variants.button(cue)),
            ) {
                match action {
                    study::Action::Playback(command) => self.learning_action(ui.ctx(), command),
                    study::Action::ToggleTranslation => {
                        if let (Some(cue), Some(video)) = (toggle, self.path.clone()) {
                            self.playback.dual = true;
                            self.save_playback_preferences();
                            if let Err(error) = self.variants.toggle(
                                ui.ctx(),
                                &video,
                                &self.sidebar.db,
                                cue,
                                self.player.sidecar_path(),
                            ) {
                                self.player.notice = Some(format!("Subtitle variant · {error:#}"));
                            }
                        }
                    }
                    study::Action::Speed(rate) => {
                        if self.player.rate() != rate {
                            self.player.set_rate(rate);
                            self.save_playback_preferences();
                        }
                    }
                    study::Action::Save(word, meaning, sentence) => {
                        self.player.notice =
                            Some(match self.sidebar.save_word(&word, &meaning, &sentence) {
                                Ok(()) => format!("Saved to Words · {word}"),
                                Err(err) => format!("Saving word · {err:#}"),
                            });
                    }
                }
            }
            return;
        }
        let padding = vec2(6.0, 1.0) * scale;
        let line_spacing = 3.0 * scale;
        let translation = self
            .translator
            .view(TranslationSurface::Video)
            .filter(|translation| translation.source == text);
        let lines: Vec<_> = text
            .lines()
            .map(|line| (line, size, WHITE))
            .chain(translation.into_iter().flat_map(|translation| {
                let color = if translation.failed() {
                    Color32::LIGHT_RED
                } else {
                    Color32::from_gray(215)
                };
                translation
                    .text()
                    .lines()
                    .map(move |line| (line, size * 0.85, color))
            }))
            .map(|(line, size, color)| {
                let galley = ui.painter().layout(
                    line.to_owned(),
                    FontId::proportional(size),
                    color,
                    (rect.width() - 80.0).min(rect.width() * 0.85),
                );
                (galley, color)
            })
            .collect();
        if lines.is_empty() {
            return;
        }
        let width = lines
            .iter()
            .map(|(line, _)| line.size().x)
            .fold(0.0, f32::max)
            + padding.x * 2.0;
        let height = lines
            .iter()
            .map(|(line, _)| line.size().y + line_spacing)
            .sum::<f32>()
            - padding.y;
        let bottom = caption_bottom(rect, controls);
        let default = Rect::from_min_size(
            pos2(rect.center().x - width * 0.5, bottom - height),
            vec2(width, height),
        );
        let placed = self.caption_drag.place(
            ui,
            "captions-overlay",
            default,
            overlays::drag_area(rect),
            placement,
        );
        let mut y = placed.top() + padding.y;
        let p = ui.painter();
        for (layout, color) in lines {
            let place = Rect::from_min_size(
                pos2(placed.center().x - layout.size().x * 0.5, y),
                layout.size(),
            );
            p.rect_filled(
                place.expand2(padding),
                2.0 * scale,
                Color32::from_black_alpha(205),
            );
            p.galley(place.min, layout, color);
            y = place.bottom() + line_spacing;
        }
        if !self.playback.translation_enabled
            || components::LOCAL
                .engine(subtitle_translation::Language::Russian)
                .is_none()
        {
            return;
        }
        let icon_x = if placed.right() + 26.0 <= rect.right() - 4.0 {
            placed.right() + 3.0
        } else {
            (placed.left() - 26.0).max(rect.left() + 4.0)
        };
        let icon = Rect::from_min_size(pos2(icon_x, placed.top()), vec2(23.0, 23.0));
        p.rect_filled(icon, 4.0, Color32::from_black_alpha(205));
        let label = "Translate subtitle";
        let response = ui.interact(
            icon,
            ui.scope_id().with("translate-video-subtitle"),
            Sense::click(),
        );
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        controls::draw_scaled(
            p,
            icon.center(),
            Icon::Translate,
            if response.hovered() {
                WHITE
            } else {
                Color32::from_gray(190)
            },
            0.74,
        );
        if let Some(target) = subtitle_translation::choose(response, &text)
            && let Some(video) = self.path.clone()
        {
            if self.player.is_playing() {
                self.toggle_playback();
            }
            self.translator.request(
                ui.ctx(),
                &video,
                &self.sidebar.db,
                text,
                TranslationSurface::Video,
                target,
            );
        }
    }

    fn empty(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let center = rect.center();
        let button_rect = Rect::from_center_size(center - vec2(0.0, 16.0), vec2(64.0, 48.0));
        let response = ui
            .interact(
                button_rect,
                ui.scope_id().with("open-media"),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter().rect_filled(
            button_rect,
            13.0,
            if response.hovered() {
                Color32::from_rgb(227, 0, 43)
            } else {
                RED
            },
        );
        draw(ui.painter(), button_rect.center(), Icon::Play, WHITE);
        let label = Rect::from_center_size(center + vec2(0.0, 37.0), vec2(114.0, 28.0));
        if response.clicked()
            || ui
                .put(
                    label,
                    egui::Button::new(RichText::new("Open video").size(15.0)).frame(false),
                )
                .clicked()
        {
            self.picker(ui.ctx(), Picker::Media);
        }
    }

    fn title_bar(&mut self, ui: &mut egui::Ui, rect: Rect) {
        gradient(
            ui.painter(),
            Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 73.0)),
            Color32::from_black_alpha(175),
            Color32::TRANSPARENT,
        );
        let right = rect.right() - 14.0;
        ui.painter().image(
            self.title_icon.id(),
            Rect::from_center_size(
                pos2(rect.left() + 30.0, rect.top() + 30.0),
                vec2(26.0, 26.0),
            ),
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        let area = Rect::from_min_max(
            pos2(rect.left() + 48.0, rect.top() + 12.0),
            pos2(right - 84.0, rect.top() + 48.0),
        );
        ui.painter_at(area).text(
            area.left_center(),
            Align2::LEFT_CENTER,
            &self.title,
            FontId::proportional(18.0),
            WHITE,
        );
        let open = Rect::from_center_size(pos2(right - 57.0, rect.top() + 27.0), vec2(38.0, 34.0));
        if button(ui, open, "Open file (Ctrl+O)", Icon::Folder).clicked() {
            self.picker(ui.ctx(), Picker::Media);
        }
        let toggle =
            Rect::from_center_size(pos2(right - 18.0, rect.top() + 27.0), vec2(34.0, 34.0));
        let (label, icon) = if self.sidebar.open {
            ("Close library", Icon::PanelClose)
        } else {
            ("Open library", Icon::PanelOpen)
        };
        if named_button(ui, toggle, "library-toggle", label, icon).clicked() {
            self.sidebar.toggle_open();
            self.menu = None;
            ui.ctx().request_repaint();
        }
    }

    fn control_bar(&mut self, ui: &egui::Ui, rect: Rect, position: f64) {
        let left = rect.left() + 12.0;
        let right = rect.right() - 12.0;
        let y = rect.bottom() - 25.0;
        let step = (rect.width() / 7.2).clamp(35.0, 53.0);
        let btn = |x| Rect::from_center_size(pos2(x, y), vec2(step, 42.0));
        let alarm = self
            .clock
            .alarm_countdown()
            .map(|remaining| format!("Alarm in {remaining}"))
            .or_else(|| {
                matches!(self.video_dialog, Some(dialogs::Dialog::Alarm)).then(|| "Alarm".into())
            });
        let caption_slot = if alarm.is_some() { 3.5 } else { 2.5 };
        let captions = btn(right - step * caption_slot);
        let p = ui.painter();
        gradient(
            p,
            Rect::from_min_max(pos2(rect.left(), rect.bottom() - 100.0), rect.max),
            Color32::TRANSPARENT,
            Color32::from_black_alpha(232),
        );
        let track = Rect::from_center_size(
            pos2(rect.center().x, rect.bottom() - SEEK_OFFSET),
            vec2(right - left, 5.0),
        );
        let duration = self.player.duration();
        let display_position = self
            .wheel_seek
            .as_ref()
            .map_or(position, |seek| seek.target);
        let (seek, seek_hover) = seekbar(ui, track, display_position, duration, &mut self.drag);
        if let Some(seek) = seek {
            self.drag = None;
            self.seek(seek, true);
        } else if self.drag.is_some() {
            self.wheel_seek = None;
        }
        if self.playback.show_ab {
            self.learning.markers(ui, track, duration);
            for (index, (label, hint, selected, enabled, action)) in [
                (
                    "A",
                    "Set A ( [ )",
                    self.learning.media.a.is_some(),
                    true,
                    Learn::Start,
                ),
                (
                    "B",
                    "Set B ( ] )",
                    self.learning.media.b.is_some(),
                    self.learning.media.a.is_some_and(|a| position - a >= 0.08),
                    Learn::End,
                ),
                (
                    "Loop",
                    "Toggle A–B (Shift+L)",
                    self.learning.ab,
                    self.learning.range().is_some(),
                    Learn::Toggle,
                ),
                (
                    "×",
                    "Clear A–B (Shift+R)",
                    false,
                    self.learning.media.a.is_some() || self.learning.media.b.is_some(),
                    Learn::Reset,
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let center = pos2(right - 14.0 - (3 - index) as f32 * 30.0, track.top() - 16.0);
                let area = Rect::from_center_size(center, vec2(28.0, 22.0));
                if learning::repeat_button(ui, area, label, hint, selected, enabled) {
                    self.learning_action(ui.ctx(), action);
                }
            }
        }

        let (icon, label) = if self.player.ended() {
            (Icon::Replay, "Replay")
        } else if self.player.is_playing() {
            (Icon::Pause, "Pause (k)")
        } else {
            (Icon::Play, "Play (k)")
        };
        if named_button(ui, btn(left + step * 0.5), "play-pause", label, icon).clicked() {
            self.toggle_playback();
        }
        let volume = if self.player.muted {
            0.0
        } else {
            self.player.volume
        };
        let audio_icon = if volume == 0.0 {
            Icon::Mute
        } else if volume < 0.5 {
            Icon::Quiet
        } else {
            Icon::Sound
        };
        let label = if self.player.muted {
            "Unmute (m)"
        } else {
            "Mute (m)"
        };
        let sound = btn(left + step * 1.5);
        if button(ui, sound, label, audio_icon).clicked() {
            self.player.toggle_mute();
        }
        let inline_volume = rect.width() >= 535.0;
        let volume_origin = if inline_volume {
            pos2(sound.right() + 5.0, y)
        } else {
            pos2(left + 5.0, rect.bottom() - 100.0)
        };
        let slider = Rect::from_min_size(volume_origin + vec2(42.0, -1.5), vec2(54.0, 3.0));
        let limit = if volume >= 1.0 { MAX_VOLUME } else { 1.0 };
        let volume_rect = Rect::from_min_max(
            volume_origin - vec2(6.0, 14.0),
            slider.left_center() + vec2(slider.width() * limit + 10.0, 14.0),
        );
        let volume_id = ui.scope_id().with("volume");
        self.volume_open = ui.ctx().is_being_dragged(volume_id)
            || ui.input(|i| {
                i.pointer.hover_pos().is_some_and(|pos| {
                    sound.contains(pos)
                        || (self.volume_open && sound.union(volume_rect).contains(pos))
                })
            });
        if self.volume_open {
            if !inline_volume {
                p.rect_filled(volume_rect, 6.0, PANEL_BACKGROUND);
            }
            let wheel = if ui.input(|i| {
                i.pointer
                    .hover_pos()
                    .is_some_and(|pos| sound.contains(pos) || volume_rect.contains(pos))
            }) {
                wheel_step(ui.ctx())
            } else {
                0.0
            };
            let level =
                (((volume * 100.0).round() + VOLUME_STEP * wheel) / 100.0).clamp(0.0, MAX_VOLUME);
            let limit = if level >= 1.0 { MAX_VOLUME } else { limit };
            let adjusted = volume_slider(ui, slider, volume_id, level, limit).unwrap_or(level);
            if adjusted != volume {
                self.player.set_volume(adjusted);
                ui.ctx().request_repaint();
            }
        }

        let time_x = if self.volume_open && inline_volume {
            volume_rect.right() + 5.0
        } else {
            left + step * 2.0 + 4.0
        };
        let right_buttons = 4 + u8::from(alarm.is_some());
        let time_end = right - step * f32::from(right_buttons) - 3.0;
        if time_x < time_end {
            let current = timestamp(self.drag.unwrap_or(display_position));
            let full = duration.map_or_else(
                || current.clone(),
                |d| format!("{current} / {}", timestamp(d)),
            );
            let font = FontId::proportional(13.0);
            let mut label = p.layout_no_wrap(full, font.clone(), WHITE);
            if label.size().x > time_end - time_x {
                label = p.layout_no_wrap(current, font, WHITE);
            }
            if label.size().x <= time_end - time_x {
                p.galley(pos2(time_x, y - label.size().y * 0.5), label, WHITE);
            }
        }

        let study = btn(right - step * (caption_slot + 1.0));
        if button(ui, study, "Language learning", Icon::Translate).clicked() {
            self.menu = (self.menu != Some(Menu::Study)).then_some(Menu::Study);
        }
        if self.learning.media.study {
            p.rect_filled(
                Rect::from_center_size(study.center() + vec2(0., 12.), vec2(22., 2.)),
                1.,
                RED,
            );
        }
        self.caption_button(ui, captions);
        if let Some(label) = alarm {
            let alarm = btn(right - step * 2.5);
            if named_button(ui, alarm, "alarm", &label, Icon::Alarm).clicked() {
                self.time_action(ui.ctx(), TimeAction::Alarm);
            }
        }
        let settings = btn(right - step * 1.5);
        if button(ui, settings, "Settings", Icon::Settings).clicked() {
            self.menu = self
                .menu
                .is_none_or(|menu| {
                    matches!(
                        menu,
                        Menu::Study | Menu::Frequency | Menu::Subtitles | Menu::SubtitleLanguage
                    )
                })
                .then_some(Menu::Settings);
        }
        let full = if self.fullscreen {
            ("Exit full screen (f)", Icon::ExitFullscreen)
        } else {
            ("Full screen (f)", Icon::Fullscreen)
        };
        if button(ui, btn(right - step * 0.5), full.0, full.1).clicked() {
            self.fullscreen(ui.ctx(), !self.fullscreen);
        }
        if let (Some(time), Some(duration)) = (seek_hover, duration) {
            let key = self
                .player
                .info
                .as_ref()
                .and_then(|info| info.current_video);
            let tolerance = (duration * 20.0 / f64::from(track.width())).clamp(0.35, 8.0);
            let image = if let Some(file) = self
                .path
                .as_ref()
                .filter(|_| key.is_some() && !self.player.is_loading() && self.wheel_seek.is_none())
            {
                self.storyboard
                    .as_mut()
                    .filter(|board| Some(board.track()) == key)
                    .and_then(|board| board.image(ui.ctx(), time))
                    .or_else(|| {
                        self.preview
                            .get(ui.ctx(), file, key, time, tolerance, self.network_file)
                    })
            } else {
                self.preview.cancel();
                None
            };
            let height = if image.is_some() { 121.0_f32 } else { 26.0 }
                .min(rect.height() - SEEK_OFFSET - 12.0);
            let width = if image.is_some() { 186.0 } else { 72.0 };
            let x = track.left() + track.width() * (time / duration).clamp(0.0, 1.0) as f32;
            let margin = width * 0.5;
            let center = x.clamp(rect.left() + margin, rect.right() - margin);
            let card = Rect::from_min_size(
                pos2(center - margin, track.top() - height - 8.0),
                vec2(width, height),
            );
            let p = ui
                .ctx()
                .layer_painter(egui::LayerId::new(
                    egui::Order::Tooltip,
                    ui.scope_id().with("seek-preview"),
                ))
                .with_clip_rect(rect.intersect(ui.clip_rect()));
            p.rect_filled(card, 6.0, PANEL_BACKGROUND);
            if let Some(image) = image {
                let thumb =
                    Rect::from_min_max(card.min + vec2(4.0, 4.0), card.max - vec2(4.0, 23.0));
                p.image(
                    image.id(),
                    fit(thumb, image.size_vec2()),
                    Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                    WHITE,
                );
            }
            p.text(
                pos2(center, card.bottom() - 11.0),
                Align2::CENTER_CENTER,
                timestamp(time),
                FontId::proportional(13.0),
                WHITE,
            );
        } else {
            self.preview.cancel();
        }
    }

    fn caption_button(&mut self, ui: &egui::Ui, rect: Rect) {
        if button(ui, rect, "Subtitles (CC)", Icon::Captions).clicked() {
            self.menu = (!matches!(self.menu, Some(Menu::Subtitles | Menu::SubtitleLanguage)))
                .then_some(Menu::Subtitles);
        }
        if self.player.captions != Captions::Off {
            let center = rect.center() + vec2(0.0, 12.0);
            ui.painter()
                .rect_filled(Rect::from_center_size(center, vec2(22.0, 2.0)), 1.0, RED);
        }
    }

    fn settings(&mut self, ctx: &egui::Context, player_rect: Rect, menu: Menu) {
        if matches!(menu, Menu::Subtitles | Menu::Study | Menu::Frequency)
            && matches!(self.selected_caption, Captions::Track(_))
        {
            self.player.read_transcript();
        }
        let info = self.player.info.as_deref();
        let current_video = info.and_then(|i| i.current_video);
        let current_audio = info.and_then(|i| i.current_audio);
        let video_label = |t: &Track| {
            t.height
                .map_or_else(|| t.codec.to_uppercase(), |h| format!("{h}p"))
        };
        let audio_label = |t: &Track| {
            t.language.as_ref().map_or_else(
                || format!("Track {} · {}", t.index + 1, t.codec.to_uppercase()),
                |lang| format!("{lang} · {}", t.codec.to_uppercase()),
            )
        };
        let caption_label = |t: &Track| {
            t.language
                .clone()
                .unwrap_or_else(|| format!("Track {} · {}", t.index + 1, t.codec.to_uppercase()))
        };
        let video_tracks = info.map_or(&[][..], |i| i.video.as_slice());
        let audio_tracks = info.map_or(&[][..], |i| i.audio.as_slice());
        let text_tracks = info.map_or(&[][..], |i| i.captions.as_slice());
        let normal = |speed: f64| {
            if speed == 1.0 {
                "Normal".to_owned()
            } else {
                format!("{speed}×")
            }
        };
        let (title, rows) = match menu {
            Menu::Settings => {
                let mut rows = vec![
                    Row::page("Playback speed", normal(self.player.rate()), Menu::Speed),
                    Row::toggle(
                        "Loop video",
                        self.playback.loop_video,
                        RowAction::ToggleLoopVideo,
                    ),
                    Row::toggle(
                        "A–B controls",
                        self.playback.show_ab,
                        RowAction::ToggleAbControls,
                    ),
                    Row::page("Time", String::new(), Menu::Time),
                    Row::choice("Alarm".into(), false, RowAction::Time(TimeAction::Alarm)),
                ];
                if video_tracks.len() > 1 {
                    let current = video_tracks
                        .iter()
                        .find(|t| Some(t.index) == current_video)
                        .map_or(String::new(), video_label);
                    rows.push(Row::page("Video track", current, Menu::Video));
                }
                let current = if let Some(path) = self.player.active_external_audio_path() {
                    library::title(path)
                } else {
                    audio_tracks
                        .iter()
                        .find(|t| Some(t.index) == current_audio)
                        .map_or(String::new(), audio_label)
                };
                rows.push(Row::page("Audio", current, Menu::Audio));
                rows.push(Row::choice(
                    "Settings".into(),
                    false,
                    RowAction::Settings(dialogs::SettingsTab::Controls),
                ));
                ("", rows)
            }
            Menu::Speed => (
                "Playback speed",
                [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0]
                    .into_iter()
                    .map(|s| Row::choice(normal(s), s == self.player.rate(), RowAction::Speed(s)))
                    .collect(),
            ),
            Menu::Time => (
                "Time",
                vec![
                    Row::toggle(
                        "Show clock",
                        self.playback.time.show_clock,
                        RowAction::Time(TimeAction::ToggleClock),
                    ),
                    Row::toggle(
                        "Time remaining",
                        self.playback.time.show_remaining,
                        RowAction::Time(TimeAction::ToggleRemaining),
                    ),
                ],
            ),
            Menu::Video => (
                "Video track",
                video_tracks
                    .iter()
                    .map(|t| {
                        let label = format!(
                            "{} · {} · Track {}",
                            video_label(t),
                            t.codec.to_uppercase(),
                            t.index + 1
                        );
                        Row::choice(
                            label,
                            Some(t.index) == current_video,
                            RowAction::Video(t.index),
                        )
                    })
                    .collect(),
            ),
            Menu::Audio => {
                let external = self.player.active_external_audio_path();
                let mut rows: Vec<_> = audio_tracks
                    .iter()
                    .map(|t| {
                        Row::choice(
                            audio_label(t),
                            external.is_none() && Some(t.index) == current_audio,
                            RowAction::Audio(t.index),
                        )
                    })
                    .collect();
                if let Some(path) = external {
                    rows.insert(
                        0,
                        Row::choice(library::title(path), true, RowAction::ActiveExternalAudio),
                    );
                }
                rows.push(Row::choice(
                    "Open external audio…".into(),
                    false,
                    RowAction::OpenAudio,
                ));
                if self.player.external_audio_path().is_some()
                    || self.learning.media.external_audio.is_some()
                {
                    rows.push(Row::choice(
                        "Use original audio".into(),
                        false,
                        RowAction::RemoveExternalAudio,
                    ));
                }
                rows.push(Row::toggle(
                    "Voice Boost",
                    self.player.voice_boost(),
                    RowAction::VoiceBoost,
                ));
                ("Audio", rows)
            }
            Menu::Subtitles => {
                let mut rows = vec![
                    Row::toggle(
                        "Condense",
                        self.playback.condense,
                        RowAction::ToggleCondense,
                    ),
                    Row::toggle(
                        "Show on video",
                        self.playback.captions,
                        RowAction::ToggleCaptionVisibility,
                    ),
                    Row::toggle(
                        "Auto-scroll",
                        self.playback.follow,
                        RowAction::ToggleAutoScroll,
                    ),
                ];
                for track in text_tracks {
                    let mode = Captions::Track(track.index);
                    rows.push(Row::choice(
                        caption_label(track),
                        self.selected_caption == mode,
                        RowAction::Captions(mode),
                    ));
                }
                if self.player.has_sidecar() {
                    rows.push(Row::choice(
                        "Subtitle file".into(),
                        self.selected_caption == Captions::Sidecar,
                        RowAction::Captions(Captions::Sidecar),
                    ));
                }
                rows.push(Row::choice(
                    "Open subtitle file…".into(),
                    false,
                    RowAction::OpenCaptions,
                ));
                if !self.subtitle_work_pending()
                    && !self.player.captions_loading()
                    && self.player.has_text_cues(self.selected_caption)
                    && !self.player.cues(self.selected_caption).is_empty()
                {
                    rows.push(Row::choice(
                        "Optimize Subtitles".into(),
                        false,
                        RowAction::OptimizeSubtitles,
                    ));
                }
                if self.learning.media.original_subtitles.is_some()
                    && !self.player.captions_loading()
                    && !self.optimization_in_progress()
                {
                    rows.push(Row::choice(
                        "Restore Original Subtitles".into(),
                        false,
                        RowAction::RestoreSubtitles,
                    ));
                }
                if let Some(job) = &self.subtitle_job {
                    if !job.cancelling() {
                        rows.push(Row::choice(
                            "Cancel subtitle generation".into(),
                            false,
                            RowAction::CancelSubtitles,
                        ));
                    }
                } else if !self.subtitle_work_pending()
                    && components::LOCAL.any_speech()
                    && self.subtitle_track().is_some()
                {
                    rows.push(Row::page(
                        "Generate subtitles…",
                        String::new(),
                        Menu::SubtitleLanguage,
                    ));
                }
                ("Subtitles", rows)
            }
            Menu::Study => {
                let mut rows = vec![
                    Row::toggle(
                        "Language learning",
                        self.learning.media.study,
                        RowAction::StudyMode,
                    ),
                    Row::toggle(
                        "Keep playback controls visible",
                        self.playback.keep_study_controls,
                        RowAction::KeepStudyControls,
                    ),
                    Row::toggle("English + Russian", self.playback.dual, RowAction::Dual),
                    Row::toggle(
                        "Underline parts of speech",
                        self.playback.grammar,
                        RowAction::Grammar,
                    ),
                ];
                if self.learning.media.study {
                    rows.push(Row::page(
                        "Frequency analyzer",
                        String::new(),
                        Menu::Frequency,
                    ));
                }
                if let Some(job) = &self.track_translation {
                    rows.push(Row::choice(
                        job.progress(),
                        false,
                        RowAction::TranslateTrack(job.engine),
                    ));
                    if job.paused && components::LOCAL.translates(job.engine.other()) {
                        let other = job.engine.other();
                        rows.push(Row::choice(
                            format!("Translate track with {}…", other.name()),
                            false,
                            RowAction::TranslateTrack(other),
                        ));
                    }
                } else if self.player.has_text_cues(self.selected_caption)
                    && !self.player.cues(self.selected_caption).is_empty()
                    && !self.subtitle_work_pending()
                {
                    rows.push(Row::choice(
                        "Translate track locally · Mozilla".into(),
                        false,
                        RowAction::TranslateTrack(TranslationEngine::Mozilla),
                    ));
                    rows.push(Row::choice(
                        "Translate track with Hy-MT…".into(),
                        false,
                        RowAction::TranslateTrack(TranslationEngine::HyMt),
                    ));
                }
                rows.retain(|row| !matches!(row.action, RowAction::TranslateTrack(engine) if !components::LOCAL.translates(engine)));
                ("Language learning", rows)
            }
            Menu::Frequency => {
                let mut rows = vec![
                    Row::toggle(
                        "Color English words",
                        self.learning.media.frequency_colors,
                        RowAction::FrequencyColors,
                    ),
                    Row::toggle(
                        "Show frequency color legend",
                        !self.learning.media.hide_frequency_legend,
                        RowAction::FrequencyLegend,
                    ),
                    Row::choice(
                        "Analyze all subtitles".into(),
                        false,
                        RowAction::AnalyzeFrequency,
                    ),
                ];
                let total = self
                    .frequency_report
                    .map(|counts| counts.iter().sum::<usize>());
                for (i, (label, color)) in frequency::BANDS.iter().enumerate() {
                    let value = self
                        .frequency_report
                        .map(|counts| {
                            let n = counts[i];
                            let percent = 100. * n as f64 / total.unwrap_or(0).max(1) as f64;
                            format!("{n} · {percent:.1}%")
                        })
                        .unwrap_or_default();
                    rows.push(Row {
                        label: (*label).into(),
                        value,
                        action: RowAction::FrequencyInfo(*color),
                        active: false,
                    });
                }
                if let Some(counts) = self.frequency_report {
                    rows.push(Row::choice(
                        format!("{} word occurrences", counts.iter().sum::<usize>()),
                        false,
                        RowAction::FrequencyInfo(WHITE),
                    ));
                    rows.push(Row::choice(
                        "Estimated level by vocabulary".into(),
                        false,
                        RowAction::FrequencyInfo(WHITE),
                    ));
                    rows.push(Row::choice(
                        frequency::estimate(&counts).into(),
                        false,
                        RowAction::FrequencyInfo(WHITE),
                    ));
                }
                ("Frequency analyzer", rows)
            }
            Menu::SubtitleLanguage => {
                let mut rows = Vec::new();
                for (language, model) in [
                    ("Russian", subtitle_generation::Model::GigaAm),
                    ("English", subtitle_generation::Model::ParakeetEnglish),
                    (
                        "European Languages",
                        subtitle_generation::Model::ParakeetUltra,
                    ),
                ] {
                    if !components::LOCAL.generates(model) {
                        continue;
                    }
                    rows.push(Row::choice(
                        language.into(),
                        false,
                        RowAction::GenerateSubtitles(model),
                    ));
                }
                ("Subtitle language", rows)
            }
        };

        let width = 271.0_f32.min(player_rect.width() - 20.0);
        let row_height = 36.0;
        let top = f32::from(!title.is_empty()) * 40.0;
        let max_height = (player_rect.height() - 82.0).max(64.0);
        let height = (top + row_height * rows.len() as f32 + 12.0).min(max_height);
        let origin = pos2(
            player_rect.right() - width - 15.0,
            player_rect.bottom() - height - 65.0,
        );
        let mut action = None;
        egui::Area::new(egui::Id::unique("player-settings"))
            .fixed_pos(origin)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::click());
                let p = ui.painter();
                p.rect_filled(rect, CornerRadius::same(12), PANEL_BACKGROUND);
                if !title.is_empty() {
                    let label = Rect::from_min_size(rect.min, vec2(width, top));
                    let p = ui.painter();
                    let y = label.center().y;
                    let mut title_x = label.left() + 14.0;
                    if !matches!(menu, Menu::Subtitles | Menu::Study) {
                        let resp = ui
                            .interact(label, ui.scope_id().with("back"), Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        let x = label.left() + 20.0;
                        p.line_segment(
                            [pos2(x + 2.0, y - 5.0), pos2(x - 3.0, y)],
                            egui::Stroke::new(1.5, WHITE),
                        );
                        p.line_segment(
                            [pos2(x - 3.0, y), pos2(x + 2.0, y + 5.0)],
                            egui::Stroke::new(1.5, WHITE),
                        );
                        title_x = x + 19.0;
                        if resp.clicked() {
                            action = Some(RowAction::Menu(if menu == Menu::SubtitleLanguage {
                                Menu::Subtitles
                            } else if menu == Menu::Frequency {
                                Menu::Study
                            } else {
                                Menu::Settings
                            }));
                        }
                    }
                    p.text(
                        pos2(title_x, y),
                        Align2::LEFT_CENTER,
                        title,
                        FontId::proportional(14.5),
                        WHITE,
                    );
                    p.hline(
                        rect.left()..=rect.right(),
                        label.bottom(),
                        egui::Stroke::new(1.0, Color32::from_white_alpha(28)),
                    );
                }
                let list_rect =
                    Rect::from_min_max(rect.min + vec2(0.0, top + 6.0), rect.max - vec2(0.0, 6.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(list_rect), |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    egui::ScrollArea::vertical()
                        .max_height(list_rect.height())
                        .show(ui, |ui| {
                            for row in rows {
                                let interactive = !matches!(
                                    row.action,
                                    RowAction::ActiveExternalAudio | RowAction::FrequencyInfo(_)
                                );
                                let sense = if interactive {
                                    Sense::click()
                                } else {
                                    Sense::hover()
                                };
                                let (r, resp) =
                                    ui.allocate_exact_size(vec2(width, row_height), sense);
                                let resp = if interactive {
                                    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                                } else {
                                    resp
                                };
                                let p = ui.painter();
                                if interactive && resp.hovered() {
                                    p.rect_filled(r, 0.0, Color32::from_white_alpha(27));
                                }
                                let y = r.center().y;
                                let submenu = matches!(
                                    row.action,
                                    RowAction::Menu(_)
                                        | RowAction::Settings(_)
                                        | RowAction::Time(TimeAction::Alarm)
                                );
                                let x = r.left()
                                    + if submenu || !row.value.is_empty() {
                                        14.0
                                    } else {
                                        38.0
                                    };
                                if row.active {
                                    let x = r.left() + 18.0;
                                    p.line_segment(
                                        [pos2(x - 4.0, y), pos2(x - 0.5, y + 3.0)],
                                        egui::Stroke::new(1.6, WHITE),
                                    );
                                    p.line_segment(
                                        [pos2(x - 0.5, y + 3.0), pos2(x + 5.0, y - 4.0)],
                                        egui::Stroke::new(1.6, WHITE),
                                    );
                                }
                                let mut label = egui::text::LayoutJob::simple_singleline(
                                    row.label,
                                    FontId::proportional(14.0),
                                    if let RowAction::FrequencyInfo(color) = row.action {
                                        color
                                    } else {
                                        WHITE
                                    },
                                );
                                let mut value = egui::text::LayoutJob::simple_singleline(
                                    row.value,
                                    FontId::proportional(13.0),
                                    Color32::from_gray(205),
                                );
                                let right = r.right() - if submenu { 30.0 } else { 14.0 };
                                label.wrap.max_width = (right - x).max(1.0);
                                label.wrap.max_rows = 1;
                                value.wrap.max_rows = 1;
                                let label = p.layout_job(label);
                                value.wrap.max_width = (right - x - label.size().x - 12.0).max(1.0);
                                let value = p.layout_job(value);
                                p.galley(pos2(x, y - label.size().y / 2.0), label.clone(), WHITE);
                                p.galley(
                                    pos2(right - value.size().x, y - value.size().y / 2.0),
                                    value.clone(),
                                    WHITE,
                                );
                                let clicked = resp.clicked();
                                if matches!(row.action, RowAction::ToggleCondense) {
                                    resp.on_hover_text("Skip long gaps between subtitles");
                                } else if label.elided || value.elided {
                                    resp.on_hover_text(if label.elided {
                                        label.text()
                                    } else {
                                        value.text()
                                    });
                                }
                                if submenu {
                                    draw(p, pos2(r.right() - 16.0, y), Icon::Arrow, WHITE);
                                }
                                if clicked {
                                    action = Some(row.action);
                                }
                            }
                        });
                });
            });
        if let Some(selected) = action {
            self.menu = None;
            match selected {
                RowAction::Menu(page) => {
                    if page == Menu::Frequency {
                        self.frequency_report = None;
                    }
                    self.menu = Some(page);
                }
                RowAction::FrequencyInfo(_) => {}
                RowAction::FrequencyColors => {
                    self.learning.media.frequency_colors = !self.learning.media.frequency_colors;
                    self.save_media_preferences();
                    self.menu = Some(Menu::Frequency);
                }
                RowAction::FrequencyLegend => {
                    self.learning.media.hide_frequency_legend =
                        !self.learning.media.hide_frequency_legend;
                    self.save_media_preferences();
                    self.menu = Some(Menu::Frequency);
                }
                RowAction::AnalyzeFrequency => {
                    let cues = self
                        .track_translation
                        .as_ref()
                        .filter(|job| job.show_generated_track())
                        .map_or_else(
                            || self.player.cues(self.selected_caption),
                            |job| job.display.as_slice(),
                        );
                    self.frequency_report = Some(frequency::count(cues));
                    self.menu = Some(Menu::Frequency);
                }
                RowAction::KeepStudyControls => {
                    self.playback.keep_study_controls = !self.playback.keep_study_controls;
                    self.save_playback_preferences();
                    self.menu = Some(Menu::Study);
                }
                RowAction::StudyMode | RowAction::Dual | RowAction::Grammar => {
                    match selected {
                        RowAction::StudyMode => {
                            self.learning.media.study = !self.learning.media.study;
                            self.save_media_preferences();
                            if self.learning.media.study {
                                self.playback.captions = true;
                                study::warm_dictionary();
                                self.update_captions();
                            }
                        }
                        RowAction::Dual => self.playback.dual = !self.playback.dual,
                        _ => self.playback.grammar = !self.playback.grammar,
                    }
                    self.save_playback_preferences();
                    self.menu = Some(Menu::Study);
                }
                RowAction::TranslateTrack(engine) => {
                    if self
                        .track_translation
                        .as_ref()
                        .is_some_and(|job| job.engine != engine)
                    {
                        self.track_translation = None;
                    }
                    if let Some(job) = &mut self.track_translation {
                        if job.paused {
                            job.paused = false;
                        } else {
                            job.pause();
                        }
                    } else {
                        let original = match self.selected_caption {
                            Captions::Track(id) => Some(OriginalSubtitles::Embedded(id)),
                            Captions::Sidecar => self
                                .player
                                .sidecar_path()
                                .map(|p| OriginalSubtitles::Sidecar(p.into())),
                            Captions::Off => None,
                        };
                        if let Some(original) = original {
                            let cues = self.player.cues(self.selected_caption);
                            if !cues.is_empty()
                                && let Some(video) = &self.path
                            {
                                match subtitle_translation::TrackTranslation::new(
                                    video, cues, original, engine,
                                ) {
                                    Ok(job) => {
                                        self.track_translation = Some(job);
                                        self.learning.media.study = true;
                                        self.save_media_preferences();
                                        self.playback.captions = true;
                                        self.update_captions();
                                        self.save_playback_preferences();
                                    }
                                    Err(err) => {
                                        self.player.notice = Some(format!(
                                            "Opening translation checkpoint · {err:#}"
                                        ))
                                    }
                                }
                            }
                        }
                    }
                    self.menu = Some(Menu::Study);
                }
                RowAction::Settings(tab) => {
                    self.video_dialog = Some(dialogs::Dialog::Settings(tab))
                }
                RowAction::Speed(rate) if rate != self.player.rate() => self.player.set_rate(rate),
                RowAction::ToggleLoopVideo => {
                    self.playback.loop_video = !self.playback.loop_video;
                    self.save_playback_preferences();
                }
                RowAction::ToggleAbControls => {
                    self.playback.show_ab = !self.playback.show_ab;
                    self.save_playback_preferences();
                }
                RowAction::Time(action) => {
                    self.time_action(ctx, action);
                    if menu == Menu::Time {
                        self.menu = Some(Menu::Time);
                    }
                }
                RowAction::Video(id) => {
                    self.learning.media.video = Some(id);
                    self.save_media_preferences();
                    if Some(id) != current_video {
                        self.player.select_video(id);
                    }
                }
                RowAction::Audio(id) => {
                    self.requested_audio = None;
                    self.learning.media.audio = Some(id);
                    self.learning.media.external_audio = None;
                    self.save_media_preferences();
                    if Some(id) != current_audio || self.player.external_audio_path().is_some() {
                        self.player.select_audio(id);
                    }
                }
                RowAction::OpenAudio => self.picker(ctx, Picker::Audio),
                RowAction::RemoveExternalAudio => {
                    self.requested_audio = None;
                    self.learning.media.external_audio = None;
                    self.player.select_external_audio(None);
                    self.save_media_preferences();
                }
                RowAction::ToggleCaptionVisibility => self.learning_action(ctx, Learn::Visible),
                RowAction::ToggleAutoScroll => {
                    self.playback.follow = !self.playback.follow;
                    if self.playback.follow {
                        self.learning.clear_follow();
                    }
                    self.save_playback_preferences();
                    ctx.request_repaint();
                }
                RowAction::ToggleCondense => {
                    self.playback.condense = !self.playback.condense;
                    self.save_playback_preferences();
                    if !self.playback.condense {
                        self.player.set_forward_skip(None);
                    }
                    self.update_captions();
                    ctx.request_repaint();
                }
                RowAction::Captions(caption) => {
                    self.playback.captions = true;
                    self.learning_action(ctx, Learn::Track(caption));
                }
                RowAction::OpenCaptions => self.picker(ctx, Picker::Captions),
                RowAction::OptimizeSubtitles => self.optimize_subtitles(ctx),
                RowAction::RestoreSubtitles => self.restore_subtitles(ctx),
                RowAction::GenerateSubtitles(model) => self.generate_subtitles(ctx, model),
                RowAction::CancelSubtitles => {
                    if let Some(job) = &self.subtitle_job {
                        job.cancel();
                    }
                }
                RowAction::VoiceBoost => self.player.set_voice_boost(!self.player.voice_boost()),
                _ => {}
            }
        }
    }
}

fn caption_bottom(rect: Rect, controls: bool) -> f32 {
    rect.bottom() - if controls { 92.0 } else { 22.0 }
}

fn bitmap_textures(ui: &egui::Ui, frame: &BitmapFrame) -> Vec<(Rect, egui::TextureHandle)> {
    let canvas = vec2(f32::from(frame.width), f32::from(frame.height));
    if canvas.x == 0.0 || canvas.y == 0.0 {
        return Vec::new();
    }
    frame
        .compositions
        .iter()
        .filter_map(|sprite| {
            let size = [usize::from(sprite.width), usize::from(sprite.height)];
            if size.contains(&0)
                || sprite.rgba.len() != size[0] * size[1] * 4
                || size
                    .iter()
                    .any(|&length| length > ui.input(|i| i.max_texture_side))
            {
                return None;
            }
            let position = vec2(f32::from(sprite.x), f32::from(sprite.y)) / canvas;
            let size_uv = vec2(f32::from(sprite.width), f32::from(sprite.height)) / canvas;
            Some((
                Rect::from_min_size(position.to_pos2(), size_uv),
                ui.ctx().load_texture(
                    "bitmap subtitle",
                    egui::ColorImage::from_rgba_unmultiplied(size, &sprite.rgba),
                    egui::TextureOptions::LINEAR,
                ),
            ))
        })
        .collect()
}

fn wheel_step(ctx: &egui::Context) -> f32 {
    ctx.input_mut(|input| {
        let mut steps = 0.0_f32;
        input.events.retain(|event| {
            if let egui::Event::MouseWheel { delta, .. } = event
                && delta.y != 0.0
            {
                steps += delta.y.signum();
                false
            } else {
                true
            }
        });
        steps.clamp(-1.0, 1.0)
    })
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
                        self.selected_caption,
                        self.track_translation
                            .as_ref()
                            .filter(|job| job.show_generated_track())
                            .map(|job| job.display.as_slice()),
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
