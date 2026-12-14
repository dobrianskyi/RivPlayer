use super::{
    App, Arc, BitmapFrame, Captions, Color32, CondensedPosition, Duration, FORWARD_SKIP_LEAD,
    FontId, Icon, Pos2, Rect, SEEK_OFFSET, Sense, TranslationEngine, TranslationSurface, WHITE,
    components, controls, cue_variants, egui, learning, overlays, pos2, study,
    subtitle_translation, vec2,
};
pub(super) struct BitmapOverlay {
    frame: Arc<BitmapFrame>,
    textures: Vec<(Rect, egui::TextureHandle)>,
}

impl App {
    pub(super) fn condense_playback(&mut self, ctx: &egui::Context) {
        if !self.playback.condense
            || !self.media.player.is_playing()
            || self.media.player.is_loading()
            || self.media.player.error.is_some()
            || self.media.player.repeat().is_some()
            || self.media.player.captions_loading()
            || self.media.player.forward_skip_pending()
            || self.drag.is_some()
            || self.wheel_seek.is_some()
        {
            return;
        }
        let position = self.media.player.position();
        let cues = self.media.player.cues(self.subtitles.selected_caption);
        let start = self
            .media
            .player
            .cue_start(self.subtitles.selected_caption, position)
            .min(cues.len());
        let cues = &cues[start.saturating_sub(1)..];
        match learning::condensed_position(cues, position) {
            Some(CondensedPosition::PlayUntil(end)) => {
                let rate = self.media.player.rate();
                let latest = position + FORWARD_SKIP_LEAD * rate;
                if let Some(skip) = learning::next_condensed_skip(cues, end, latest)
                    && self
                        .media
                        .player
                        .duration()
                        .is_none_or(|end| skip.target() < end)
                {
                    self.media.player.set_forward_skip(Some(skip));
                    ctx.request_repaint();
                    return;
                }
                let remaining = (end - position) / rate;
                if remaining < 0.04 {
                    ctx.request_repaint_after(Duration::from_secs_f64(remaining.max(0.002)));
                }
            }
            Some(CondensedPosition::JumpTo(start))
                if self.media.player.duration().is_none_or(|end| start < end) =>
            {
                self.seek_to(start);
                self.study.condense_preroll = true;
            }
            Some(CondensedPosition::JumpTo(_) | CondensedPosition::End) => {
                self.media.player.finish();
                self.media.mpris_seeked = true;
            }
            None => {}
        }
    }

    pub(super) fn paint_captions(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        video_rect: Option<Rect>,
        controls: bool,
        time: f64,
    ) {
        let placement = &mut self.study.learning.media.caption;
        let scale = placement.scale();
        if let Some(frame) = self.media.player.bitmap_at(time)
            && let Some(video_rect) = video_rect
        {
            if self
                .subtitles
                .bitmap_captions
                .as_ref()
                .is_none_or(|cache| !Arc::ptr_eq(&cache.frame, &frame))
            {
                self.subtitles.bitmap_captions = Some(BitmapOverlay {
                    textures: bitmap_textures(ui, &frame),
                    frame,
                });
            }
            let textures = &self.subtitles.bitmap_captions.as_ref().unwrap().textures;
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
            let placed = self.subtitles.caption_drag.place(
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
            self.subtitles.variants.retain_current_cue(None);
            return;
        }
        self.subtitles.bitmap_captions = None;
        let mut toggle = None;
        let text = if self.study.learning.media.study && self.media.player.captions != Captions::Off
        {
            let job = self
                .subtitles
                .track_translation
                .as_ref()
                .filter(|job| job.show_generated_track());
            let cues = job.map_or_else(
                || self.media.player.cues(self.media.player.captions),
                |j| j.display.as_slice(),
            );
            let track_engine = if self.media.player.captions == Captions::Sidecar {
                self.media
                    .player
                    .sidecar_path()
                    .and_then(TranslationEngine::from_path)
            } else {
                None
            };
            let until = cues.partition_point(|cue| cue.start <= time);
            let mut active = Vec::new();
            let mut toggle_line = 0;
            let from = if job.is_none() {
                self.media
                    .player
                    .cue_start(self.media.player.captions, time)
                    .min(until)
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
            self.subtitles
                .variants
                .retain_current_cue(toggle.as_ref().map(|cue| &cue.key));
            if let Some(cue) = &toggle
                && let Some(ru) = self.subtitles.variants.selected(&cue.key)
            {
                active[toggle_line] = format!("{}\n{ru}", cue.key.english);
            }
            if active.is_empty() {
                self.media.player.caption_at(time)
            } else {
                Some(active.join("\n"))
            }
        } else {
            self.subtitles.variants.retain_current_cue(None);
            self.media.player.caption_at(time)
        };
        let text = match text {
            Some(text) => text,
            None if self.study.learning.media.study
                && self.playback.captions
                && (self.study.learning.media.a.is_some()
                    || self.study.learning.media.b.is_some()) =>
            {
                String::new()
            }
            None => return,
        };
        let size = (rect.height() * 0.048).clamp(16.0, 40.0) * scale;
        if self.study.learning.media.study {
            if let Some(action) = study::paint(
                &mut self.study.caption_words,
                ui,
                rect,
                caption_bottom(rect, controls),
                size,
                &text,
                study::DisplayOptions {
                    dual: self.playback.dual,
                    colors: self.playback.grammar,
                    frequency_colors: self.study.learning.media.frequency_colors,
                    show_frequency_legend: !self.study.learning.media.hide_frequency_legend,
                    looping: self.study.learning.cue_loop.is_some(),
                    has_a: self.study.learning.media.a.is_some(),
                    has_b: self.study.learning.media.b.is_some(),
                    playing: self.media.player.is_playing()
                        && (self.study.learning.ab || self.study.learning.range().is_none()),
                    rate: self.media.player.rate(),
                    variant: toggle
                        .as_ref()
                        .filter(|cue| self.subtitles.variants.can_switch(cue))
                        .map(|cue| self.subtitles.variants.button(cue)),
                },
            ) {
                match action {
                    study::Action::Playback(command) => self.learning_action(ui.ctx(), command),
                    study::Action::ToggleTranslation => {
                        if let (Some(cue), Some(video)) = (toggle, self.library.path.clone()) {
                            self.playback.dual = true;
                            self.save_playback_preferences();
                            if let Err(error) = self.subtitles.variants.toggle(
                                ui.ctx(),
                                &video,
                                &self.library.sidebar.db,
                                cue,
                                self.media.player.sidecar_path(),
                            ) {
                                self.media.player.notice =
                                    Some(format!("Subtitle variant · {error:#}"));
                            }
                        }
                    }
                    study::Action::Speed(rate) => {
                        if self.media.player.rate() != rate {
                            self.media.player.set_rate(rate);
                            self.save_playback_preferences();
                        }
                    }
                    study::Action::Save(word, meaning, sentence) => {
                        self.media.player.notice = Some(
                            match self.library.sidebar.save_word(&word, &meaning, &sentence) {
                                Ok(()) => format!("Saved to Words · {word}"),
                                Err(err) => format!("Saving word · {err:#}"),
                            },
                        );
                    }
                }
            }
            return;
        }
        let padding = vec2(6.0, 1.0) * scale;
        let line_spacing = 3.0 * scale;
        let translation = self
            .subtitles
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
        let placed = self.subtitles.caption_drag.place(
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
            && let Some(video) = self.library.path.clone()
        {
            if self.media.player.is_playing() {
                self.toggle_playback();
            }
            self.subtitles.translator.request(
                ui.ctx(),
                &video,
                &self.library.sidebar.db,
                text,
                TranslationSurface::Video,
                target,
            );
        }
    }
}
pub(super) fn caption_bottom(rect: Rect, controls: bool) -> f32 {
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
