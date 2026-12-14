use super::*;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Menu {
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

impl App {
    pub(super) fn settings(&mut self, ctx: &egui::Context, player_rect: Rect, menu: Menu) {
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
