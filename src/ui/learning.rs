use std::ops::Range;

use eframe::egui::{self, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};
use rivplayer::engine::{Captions, Cue, ForwardSkip, Player, Repeat, active_cue};

use super::{
    controls::{Icon, PANEL_BACKGROUND, action_icon, draw_scaled},
    preferences::MediaSettings,
    subtitle_translation::{self, Language, Surface, Translator},
};

#[derive(Clone, Copy)]
pub enum Command {
    Track(Captions),
    Visible,
    Go(usize),
    Edit(usize),
    Translate(usize, Language),
    DismissTranslation,
    Previous,
    Next,
    Replay,
    CueLoop,
    CueStart,
    CueEnd,
    PlayPause,
    RepeatLine(usize),
    Start,
    End,
    Toggle,
    Reset,
}

#[derive(Default)]
pub struct Learning {
    pub media: MediaSettings,
    pub ab: bool,
    pub cue_loop: Option<Repeat>,
    last_follow: Option<(Captions, usize)>,
    revealed: Option<usize>,
}

impl Learning {
    pub fn new(media: MediaSettings) -> Self {
        Self {
            media,
            ..Self::default()
        }
    }

    pub fn range(&self) -> Option<Repeat> {
        Repeat::new(self.media.a?, self.media.b?)
    }

    /// Toggle one cue boundary while keeping the opposite boundary available for editing.
    pub fn toggle_cue_mark(&mut self, start: bool, position: f64) -> bool {
        let (mark, other) = if start {
            (&mut self.media.a, self.media.b)
        } else {
            (&mut self.media.b, self.media.a)
        };
        if mark.is_some() {
            *mark = None;
        } else {
            if let Some(other) = other {
                let (a, b) = if start {
                    (position, other)
                } else {
                    (other, position)
                };
                if Repeat::new(a, b).is_none() {
                    return false;
                }
            }
            *mark = Some(position);
        }
        self.cue_loop = None;
        self.ab = self.range().is_some();
        true
    }

    pub fn select_row(&mut self, index: usize) {
        self.revealed = Some(index);
    }

    pub fn clear_follow(&mut self) {
        self.last_follow = None;
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        player: &Player,
        selected: Captions,
        translated: Option<&[Cue]>,
        follow: bool,
        can_edit: bool,
        translator: Option<&Translator>,
    ) -> Option<Command> {
        let mut command = None;
        let cues = translated.unwrap_or_else(|| player.cues(selected));
        if cues.is_empty() {
            if player.transcript_loading() && matches!(selected, Captions::Track(_)) {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("Reading subtitle track…");
                });
            } else if let Some(error) = &player.transcript_error
                && matches!(selected, Captions::Track(_))
            {
                ui.colored_label(Color32::LIGHT_RED, error);
            } else {
                ui.weak(if player.has_source() {
                    "Choose a subtitle track or open a subtitle file."
                } else {
                    "Open a video to view its subtitles."
                });
            }
            return None;
        }
        let position = player.position();
        let from = if translated.is_none() {
            player.cue_start(selected, position).min(cues.len())
        } else {
            0
        };
        let current = active_cue(&cues[from..], position).map(|i| i + from);
        let followed = follow.then(|| {
            let index = current.unwrap_or_else(|| {
                cues.partition_point(|cue| cue.start <= position)
                    .saturating_sub(1)
            });
            (selected, index)
        });
        let target = self.revealed.take().or_else(|| {
            followed
                .filter(|next| Some(*next) != self.last_follow)
                .map(|(_, index)| index)
        });
        self.last_follow = followed;
        const HEIGHT: f32 = 44.0;
        let scroll_style = &mut ui.spacing_mut().scroll;
        scroll_style.floating_allocated_width = scroll_style.bar_width + 4.0;
        let translation = translator.and_then(|translator| translator.view(Surface::Sidebar));
        let panel_height =
            translation.map_or(0.0, |_| (ui.available_height() * 0.28).clamp(60.0, 125.0));
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("subtitle-rows")
            .max_height((ui.available_height() - panel_height).max(1.0))
            .auto_shrink([false, false]);
        if let Some(index) = target {
            let row = HEIGHT + ui.spacing().item_spacing.y;
            scroll = scroll.vertical_scroll_offset(
                (index as f32 * row - ui.available_height() * 0.38).max(0.0),
            );
        }
        scroll.show_rows(ui, HEIGHT, cues.len(), |ui, rows: Range<usize>| {
            for index in rows {
                let action = row(
                    ui,
                    index,
                    &cues[index],
                    HEIGHT,
                    current == Some(index),
                    player.has_text_cues(selected),
                    can_edit,
                    translator.is_some(),
                );
                command = action.or(command);
            }
        });
        if let Some(translation) = translation {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(PANEL_BACKGROUND)
                .corner_radius(6.0)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong(translation.target.name());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if action_icon(ui, Icon::Remove, "Close translation", true).clicked() {
                                command = Some(Command::DismissTranslation);
                            }
                        });
                    });
                    egui::ScrollArea::vertical()
                        .id_salt("subtitle-translation-result")
                        .max_height((panel_height - 46.0).max(18.0))
                        .show(ui, |ui| {
                            ui.weak(&translation.source);
                            if translation.failed() {
                                ui.colored_label(Color32::LIGHT_RED, translation.text());
                            } else {
                                ui.label(translation.text());
                            }
                        });
                });
        }
        command
    }

    pub fn markers(&self, ui: &egui::Ui, track: Rect, duration: Option<f64>) {
        let Some(duration) = duration.filter(|d| *d > 0.0) else {
            return;
        };
        let x = |time: f64| track.left() + (time / duration).clamp(0.0, 1.0) as f32 * track.width();
        let color = if self.ab {
            Color32::from_rgb(132, 192, 255)
        } else {
            Color32::from_rgb(171, 181, 202)
        };
        let painter = ui.painter();
        if let Some(range) = self.range() {
            painter.rect_filled(
                Rect::from_min_max(
                    pos2(x(range.start), track.top()),
                    pos2(x(range.end), track.bottom()),
                ),
                2.0,
                color.gamma_multiply(0.50),
            );
        }
        for (mark, label) in [(self.media.a, "A"), (self.media.b, "B")] {
            if let Some(time) = mark {
                let x = x(time);
                painter.line_segment(
                    [pos2(x, track.top() - 3.0), pos2(x, track.bottom() + 3.0)],
                    Stroke::new(2.0, color),
                );
                painter.text(
                    pos2(x, track.bottom() + 5.0),
                    egui::Align2::CENTER_TOP,
                    label,
                    FontId::proportional(11.0),
                    color,
                );
            }
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum CondensedPosition {
    PlayUntil(f64),
    JumpTo(f64),
    End,
}

pub fn condensed_position(cues: &[Cue], time: f64) -> Option<CondensedPosition> {
    if cues.is_empty() {
        return None;
    }
    const MAX_PAUSE: f64 = 2.0;
    let split = cues.partition_point(|cue| cue.start <= time);
    let next = cues.get(split);
    // An earlier overlapping cue may extend further than the most recent cue.
    let previous = cues[..split]
        .iter()
        .rev()
        .find(|cue| cue.end > time || next.is_some_and(|next| next.start - cue.end <= MAX_PAUSE));
    Some(match (previous, next) {
        (Some(cue), _) if cue.end > time => CondensedPosition::PlayUntil(cue.end),
        (previous, Some(cue)) if previous.is_some() || cue.start - time <= MAX_PAUSE => {
            CondensedPosition::PlayUntil(cue.start)
        }
        (_, Some(cue)) => CondensedPosition::JumpTo(cue.start),
        (_, None) => CondensedPosition::End,
    })
}

pub fn next_condensed_skip(cues: &[Cue], mut boundary: f64, latest: f64) -> Option<ForwardSkip> {
    // Follow the same decisions through adjacent cues and short pauses.
    while boundary <= latest {
        match condensed_position(cues, boundary)? {
            CondensedPosition::JumpTo(target) => return ForwardSkip::new(boundary, target),
            CondensedPosition::PlayUntil(end) if end > boundary => boundary = end,
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
#[test]
fn condensed_playback_skips_long_gaps_and_keeps_short_pauses() {
    use CondensedPosition::*;

    let cues = [
        (2.5, 6.0),
        (3.0, 4.0),
        (6.2, 7.0),
        (9.0, 12.0),
        (36.0, 38.0),
    ]
    .map(|(start, end)| Cue {
        start,
        end,
        text: String::from("Subtitle"),
    });
    assert_eq!(condensed_position(&[], 0.0), None);
    assert_eq!(condensed_position(&cues, 0.0), Some(JumpTo(2.5)));
    assert_eq!(condensed_position(&cues, 1.0), Some(PlayUntil(2.5)));
    assert_eq!(condensed_position(&cues, 4.0), Some(PlayUntil(6.0)));
    assert_eq!(condensed_position(&cues, 6.05), Some(PlayUntil(6.2)));
    assert_eq!(condensed_position(&cues, 7.0), Some(PlayUntil(9.0)));
    assert_eq!(condensed_position(&cues, 12.0), Some(JumpTo(36.0)));
    assert_eq!(condensed_position(&cues, 35.0), Some(PlayUntil(36.0)));
    assert_eq!(condensed_position(&cues, 36.0), Some(PlayUntil(38.0)));
    assert_eq!(condensed_position(&cues, 38.0), Some(End));
    assert_eq!(next_condensed_skip(&cues, 6.0, 11.99), None);
    assert_eq!(
        next_condensed_skip(&cues, 6.0, 12.0),
        ForwardSkip::new(12.0, 36.0)
    );
    assert_eq!(next_condensed_skip(&cues, 38.0, 42.0), None);
}

fn row(
    ui: &mut egui::Ui,
    index: usize,
    cue: &Cue,
    height: f32,
    active: bool,
    text: bool,
    can_edit: bool,
    can_translate: bool,
) -> Option<Command> {
    const ACTION_WIDTH: f32 = 24.0;
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), height));
    let mut content = rect;
    let actions = [
        (Icon::Copy, "Copy subtitle", true),
        (Icon::Edit, "Edit subtitle", can_edit),
        (Icon::Translate, "Translate subtitle", true),
    ];
    let actions = &actions[..if can_translate { 3 } else { 2 }];
    if text {
        content.max.x -= actions.len() as f32 * ACTION_WIDTH;
    }
    let response = ui
        .interact(
            content,
            ui.scope_id().with(("subtitle", index)),
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = ui.rect_contains_pointer(rect);
    if hovered || active {
        let color = Color32::from_gray(if active { 46 } else { 34 });
        ui.painter().rect_filled(rect, 6.0, color);
    }
    let mut action = response.clicked().then_some(Command::Go(index));
    if text {
        for (index_in_row, &(icon, label, enabled)) in actions.iter().enumerate() {
            let center = pos2(
                content.right() + ACTION_WIDTH * (index_in_row as f32 + 0.5),
                rect.center().y,
            );
            let area = Rect::from_center_size(center, vec2(ACTION_WIDTH, ACTION_WIDTH));
            let button = ui.interact(
                area,
                ui.scope_id().with(("subtitle-action", index, label)),
                if enabled {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
            if hovered || button.has_focus() {
                let color = if button.hovered() && enabled || button.has_focus() {
                    ui.painter()
                        .rect_filled(area.shrink(1.0), 4.0, Color32::from_gray(65));
                    Color32::WHITE
                } else {
                    Color32::from_gray(if enabled { 205 } else { 125 })
                };
                draw_scaled(ui.painter(), center, icon, color, 0.78);
            }
            if matches!(icon, Icon::Translate) {
                if let Some(target) = subtitle_translation::choose(button, &cue.text) {
                    action = Some(Command::Translate(index, target));
                }
                continue;
            }
            let button = if enabled {
                button
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(label)
            } else {
                button.on_hover_text("Subtitles are loading or being generated")
            };
            if button.clicked() {
                match icon {
                    Icon::Copy => ui.ctx().copy_text(cue.text.clone()),
                    Icon::Edit => action = Some(Command::Edit(index)),
                    _ => unreachable!(),
                }
            }
        }
    }
    let seconds = cue.start.max(0.0);
    let time = format!(
        "{}:{:02}.{:01}",
        seconds as u64 / 60,
        seconds as u64 % 60,
        (seconds * 10.0) as u64 % 10
    );
    ui.painter().text(
        rect.min + vec2(7.0, 8.0),
        egui::Align2::LEFT_TOP,
        time,
        FontId::monospace(11.0),
        Color32::from_gray(180),
    );
    let bounds = Rect::from_min_max(rect.min + vec2(59.0, 5.0), content.max - vec2(6.0, 5.0));
    let mut job = egui::text::LayoutJob::simple(
        cue.text.clone(),
        FontId::proportional(13.0),
        Color32::WHITE,
        bounds.width(),
    );
    job.wrap.max_rows = 2;
    let painter = ui.painter().with_clip_rect(bounds);
    painter.galley(bounds.min, painter.layout_job(job), Color32::WHITE);
    response.on_hover_text(&cue.text).context_menu(|ui| {
        if ui.button("Repeat this line").clicked() {
            action = Some(Command::RepeatLine(index));
            ui.close();
        }
    });
    action
}

pub fn repeat_button(
    ui: &egui::Ui,
    area: Rect,
    label: &str,
    hint: &str,
    selected: bool,
    enabled: bool,
) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui
        .interact(area, ui.scope_id().with(("repeat", label)), sense)
        .on_hover_text(hint);
    let fill = if selected {
        Color32::from_rgba_unmultiplied(57, 102, 150, 220)
    } else if enabled && response.hovered() {
        Color32::from_black_alpha(210)
    } else {
        Color32::from_black_alpha(130)
    };
    let colour = if enabled {
        Color32::WHITE
    } else {
        Color32::from_gray(156)
    };
    ui.painter().rect_filled(area, 5.0, fill);
    ui.painter().text(
        area.center(),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(13.0),
        colour,
    );
    response.clicked()
}

#[test]
fn study_marks_can_be_replaced_independently() {
    let mut learning = Learning::default();
    assert!(learning.toggle_cue_mark(true, 3.));
    assert!(learning.toggle_cue_mark(false, 9.));
    assert!(learning.ab);
    assert!(learning.toggle_cue_mark(true, 5.));
    assert_eq!((learning.media.a, learning.media.b), (None, Some(9.)));
    assert!(!learning.ab);
    assert!(!learning.toggle_cue_mark(true, 10.));
    assert!(learning.toggle_cue_mark(true, 1.));
    assert!(learning.toggle_cue_mark(false, 4.));
    assert_eq!((learning.media.a, learning.media.b), (Some(1.), None));
    assert!(learning.toggle_cue_mark(false, 8.));
    assert!(learning.ab);
}
