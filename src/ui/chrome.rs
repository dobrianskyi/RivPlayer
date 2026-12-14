use super::{
    Align2, App, Captions, Color32, FontId, Icon, Instant, Key, Learn, MAX_VOLUME, Menu,
    PANEL_BACKGROUND, Picker, Pos2, RED, Rect, RichText, SEEK_OFFSET, Sense, TimeAction,
    VOLUME_STEP, WHEEL_MAX_WAIT, WHEEL_SETTLE, WHITE, WheelSeek, button, dialogs, draw, egui, fit,
    gradient, learning, named_button, pos2, seekbar, timestamp, vec2, volume_slider,
};
impl App {
    pub(super) fn queue_wheel_seek(&mut self, ctx: &egui::Context, steps: f32) {
        let now = Instant::now();
        let seek = self.wheel_seek.get_or_insert_with(|| WheelSeek {
            target: self.media.player.position(),
            started: now,
            due: now,
        });
        seek.target = (seek.target + f64::from(steps) * f64::from(self.mouse.wheel_seconds))
            .clamp(0.0, self.media.player.duration().unwrap_or(f64::MAX));
        seek.due = (now + WHEEL_SETTLE).min(seek.started + WHEEL_MAX_WAIT);
        self.media.preview.cancel();
        ctx.request_repaint();
    }

    pub(super) fn keyboard(&mut self, ctx: &egui::Context) {
        if self.library.sidebar.editing()
            || self.video_dialog.is_some()
            || self.subtitles.subtitle_editor.is_some()
        {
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
        if self.menu.is_some() || self.dialog.is_some() || !self.media.player.has_source() {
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
            self.media.player.toggle_mute();
        }
        if shortcut(Key::I, egui::Modifiers::NONE) {
            self.media.show_stats = !self.media.show_stats;
        }
        if pressed(Key::C) {
            self.learning_action(ctx, Learn::Visible);
        }
        if pressed(Key::F) {
            self.fullscreen(ctx, !self.fullscreen);
        }
        let position = self.media.player.position();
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
                self.media
                    .player
                    .set_volume(((self.media.player.volume * 100.0).round() + delta) / 100.0);
            }
        }
        if let Some(duration) = self.media.player.duration() {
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

    pub(super) fn empty(&mut self, ui: &mut egui::Ui, rect: Rect) {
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

    pub(super) fn title_bar(&mut self, ui: &mut egui::Ui, rect: Rect) {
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
        let (label, icon) = if self.library.sidebar.open {
            ("Close library", Icon::PanelClose)
        } else {
            ("Open library", Icon::PanelOpen)
        };
        if named_button(ui, toggle, "library-toggle", label, icon).clicked() {
            self.library.sidebar.toggle_open();
            self.menu = None;
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn control_bar(&mut self, ui: &egui::Ui, rect: Rect, position: f64) {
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
        let duration = self.media.player.duration();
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
            self.study.learning.markers(ui, track, duration);
            for (index, (label, hint, selected, enabled, action)) in [
                (
                    "A",
                    "Set A ( [ )",
                    self.study.learning.media.a.is_some(),
                    true,
                    Learn::Start,
                ),
                (
                    "B",
                    "Set B ( ] )",
                    self.study.learning.media.b.is_some(),
                    self.study
                        .learning
                        .media
                        .a
                        .is_some_and(|a| position - a >= 0.08),
                    Learn::End,
                ),
                (
                    "Loop",
                    "Toggle A–B (Shift+L)",
                    self.study.learning.ab,
                    self.study.learning.range().is_some(),
                    Learn::Toggle,
                ),
                (
                    "×",
                    "Clear A–B (Shift+R)",
                    false,
                    self.study.learning.media.a.is_some() || self.study.learning.media.b.is_some(),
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

        let (icon, label) = if self.media.player.ended() {
            (Icon::Replay, "Replay")
        } else if self.media.player.is_playing() {
            (Icon::Pause, "Pause (k)")
        } else {
            (Icon::Play, "Play (k)")
        };
        if named_button(ui, btn(left + step * 0.5), "play-pause", label, icon).clicked() {
            self.toggle_playback();
        }
        let volume = if self.media.player.muted {
            0.0
        } else {
            self.media.player.volume
        };
        let audio_icon = if volume == 0.0 {
            Icon::Mute
        } else if volume < 0.5 {
            Icon::Quiet
        } else {
            Icon::Sound
        };
        let label = if self.media.player.muted {
            "Unmute (m)"
        } else {
            "Mute (m)"
        };
        let sound = btn(left + step * 1.5);
        if button(ui, sound, label, audio_icon).clicked() {
            self.media.player.toggle_mute();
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
                self.media.player.set_volume(adjusted);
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
        if self.study.learning.media.study {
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
                .media
                .player
                .info
                .as_ref()
                .and_then(|info| info.current_video);
            let tolerance = (duration * 20.0 / f64::from(track.width())).clamp(0.35, 8.0);
            let image = if let Some(file) = self.library.path.as_ref().filter(|_| {
                key.is_some() && !self.media.player.is_loading() && self.wheel_seek.is_none()
            }) {
                self.media
                    .storyboard
                    .as_mut()
                    .filter(|board| Some(board.track()) == key)
                    .and_then(|board| board.image(ui.ctx(), time))
                    .or_else(|| {
                        self.media.preview.get(
                            ui.ctx(),
                            file,
                            key,
                            time,
                            tolerance,
                            self.media.network_file,
                        )
                    })
            } else {
                self.media.preview.cancel();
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
            self.media.preview.cancel();
        }
    }

    pub(super) fn caption_button(&mut self, ui: &egui::Ui, rect: Rect) {
        if button(ui, rect, "Subtitles (CC)", Icon::Captions).clicked() {
            self.menu = (!matches!(self.menu, Some(Menu::Subtitles | Menu::SubtitleLanguage)))
                .then_some(Menu::Subtitles);
        }
        if self.media.player.captions != Captions::Off {
            let center = rect.center() + vec2(0.0, 12.0);
            ui.painter()
                .rect_filled(Rect::from_center_size(center, vec2(22.0, 2.0)), 1.0, RED);
        }
    }
}
pub(super) fn wheel_step(ctx: &egui::Context) -> f32 {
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
