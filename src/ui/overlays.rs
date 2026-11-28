use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Color32, CursorIcon, FontId, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2,
    pos2, vec2,
};

use super::{
    controls::{Icon, PANEL_BACKGROUND, PANEL_BORDER, WHITE, draw_scaled},
    preferences::{ClockSize, OverlayPlacement, OverlayPosition, TimeDisplay},
    wheel_step,
};

#[derive(Clone, Copy)]
pub enum TimeAction {
    ToggleClock,
    ToggleRemaining,
    Alarm,
}

pub fn time_menu(ui: &mut egui::Ui, display: TimeDisplay) -> Option<TimeAction> {
    let mut choice = None;
    ui.menu_button("Time", |ui| {
        for (mut enabled, label, action) in [
            (display.show_clock, "Show clock", TimeAction::ToggleClock),
            (
                display.show_remaining,
                "Time remaining",
                TimeAction::ToggleRemaining,
            ),
        ] {
            if ui.checkbox(&mut enabled, label).changed() {
                choice = Some(action);
            }
        }
    });
    if ui.button("Alarm…").clicked() {
        choice = Some(TimeAction::Alarm);
    }
    if choice.is_some() {
        ui.close();
    }
    choice
}

#[derive(Default)]
pub struct Drag {
    offset: Option<Vec2>,
    dirty: bool,
}

impl Drag {
    pub fn place(
        &mut self,
        ui: &egui::Ui,
        id: &'static str,
        default: Rect,
        area: Rect,
        placement: &mut OverlayPlacement,
    ) -> Rect {
        let fit = |center: Pos2| {
            let half = (default.size() * 0.5).min(area.size() * 0.5);
            Rect::from_center_size(
                center.clamp(area.min + half, area.max - half),
                default.size(),
            )
        };
        let mut rect = placement.position.map_or(default, |pos| {
            fit(area.min + area.size() * vec2(pos.x, pos.y))
        });
        let response = ui.interact(rect, ui.scope_id().with(id), Sense::click_and_drag());
        if response.double_clicked_by(PointerButton::Primary) {
            self.dirty |= *placement != OverlayPlacement::default();
            *placement = OverlayPlacement::default();
            self.offset = None;
            rect = default;
            ui.ctx().request_repaint();
        } else if response.drag_started_by(PointerButton::Primary) {
            self.offset = ui.input(|i| i.pointer.press_origin().map(|p| rect.center() - p));
        }
        if let Some(offset) = self.offset
            && (response.dragged_by(PointerButton::Primary)
                || response.drag_stopped_by(PointerButton::Primary))
            && let Some(pointer) = ui.input(|i| i.pointer.interact_pos())
        {
            let center = pointer + offset;
            if self.dirty || center.distance_sq(rect.center()) > 9.0 {
                rect = fit(center);
                let fraction = (rect.center() - area.min) / area.size();
                placement.position = Some(OverlayPosition {
                    x: fraction.x,
                    y: fraction.y,
                });
                self.dirty = true;
            }
        }
        if response.hovered() || response.dragged() {
            let cursor = if self.offset.is_some() {
                CursorIcon::Grabbing
            } else {
                CursorIcon::Grab
            };
            ui.ctx().set_cursor_icon(cursor);
            ui.painter().rect_stroke(
                rect.expand(2.0),
                5.0,
                Stroke::new(1.0, Color32::from_white_alpha(108)),
                StrokeKind::Outside,
            );
        }
        if response.hovered() {
            let zoom = (placement.zoom + wheel_step(ui.ctx()) as i8)
                .clamp(OverlayPlacement::MIN_ZOOM, OverlayPlacement::MAX_ZOOM);
            if zoom != placement.zoom {
                placement.zoom = zoom;
                self.dirty = true;
                ui.ctx().request_repaint();
            }
        }
        rect
    }

    pub fn finish(&mut self) -> bool {
        self.offset = None;
        std::mem::take(&mut self.dirty)
    }
}

pub fn drag_area(video: Rect) -> Rect {
    let horizontal = (video.width() * 0.1).min(12.0);
    let scale = (video.height() / 180.0).min(1.0);
    Rect::from_min_max(
        video.min + vec2(horizontal, 49.0 * scale),
        video.max - vec2(horizontal, 87.0 * scale),
    )
}

#[derive(Default)]
pub struct Clock {
    minute: Option<u64>,
    text: String,
    alarm: Option<Alarm>,
    pub elapsed: Option<u16>,
    pub hours: u8,
    pub minutes: u8,
}

#[derive(Clone, Copy)]
struct Alarm {
    deadline: SystemTime,
    minutes: u16,
}

impl Clock {
    pub fn alarm_countdown(&self) -> Option<String> {
        let remaining = self
            .alarm?
            .deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default();
        let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
        Some(format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        ))
    }

    pub fn tick(&mut self, ctx: &egui::Context, visible: bool) -> bool {
        let now = SystemTime::now();
        if visible && let Ok(epoch) = now.duration_since(UNIX_EPOCH) {
            let minute = epoch.as_secs() / 60;
            if self.minute != Some(minute) {
                self.minute = Some(minute);
                self.text = local_time(epoch.as_secs()).unwrap_or_default();
            }
            ctx.request_repaint_after(Duration::from_secs((minute + 1) * 60) - epoch);
        }
        let Some(alarm) = self.alarm else {
            return false;
        };
        if let Ok(remaining) = alarm.deadline.duration_since(now)
            && !remaining.is_zero()
        {
            ctx.request_repaint_after(remaining.min(Duration::from_secs(1)));
            return false;
        }
        self.alarm = None;
        self.elapsed = Some(alarm.minutes);
        true
    }

    pub fn paint(
        &self,
        ui: &egui::Ui,
        video: Rect,
        display: TimeDisplay,
        playback: Option<(f64, f64)>,
        drag: &mut Drag,
        placement: &mut OverlayPlacement,
    ) {
        let mut text = String::new();
        if display.show_clock {
            text.push_str(&self.text);
        }
        if display.show_remaining
            && let Some((duration, position)) = playback
            && duration.is_finite()
            && duration > 0.0
        {
            if !text.is_empty() {
                text.push_str("  ");
            }
            text.push_str(&remaining_text(duration, position));
        }
        if text.is_empty() {
            return;
        }
        let mut scale = placement.scale();
        let font_size = match display.clock_size {
            ClockSize::Small => 15.0,
            ClockSize::Medium => 21.0,
            ClockSize::Large => 30.0,
        };
        let painter = ui.painter();
        let layout = |scale| {
            painter.layout_no_wrap(text.clone(), FontId::monospace(font_size * scale), WHITE)
        };
        let mut label = layout(scale);
        let max_width = (video.width() - 38.0).max(1.0);
        let width = label.size().x + 18.0 * scale;
        if width > max_width {
            scale *= max_width / width;
            label = layout(scale);
        }
        let padding = vec2(9.0, 4.0) * scale;
        let size = label.size() + padding * 2.0;
        let default = Rect::from_min_size(
            pos2(video.right() - size.x - 26.0, video.top() + 53.0),
            size,
        );
        let rect = drag.place(ui, "clock-overlay", default, drag_area(video), placement);
        ui.painter()
            .rect_filled(rect, 6.0 * scale, Color32::from_black_alpha(191));
        ui.painter()
            .galley(rect.min + padding, label, Color32::WHITE);
    }

    pub fn settings(&mut self, ui: &mut egui::Ui) -> bool {
        if let Some(countdown) = self.alarm_countdown() {
            ui.horizontal(|ui| {
                ui.label(format!("Alarm in {countdown}"));
                if ui.button("Cancel alarm").clicked() {
                    self.alarm = None;
                }
            });
            ui.separator();
        }
        let mut delay = None;
        ui.label("Pause playback after");
        ui.horizontal_wrapped(|ui| {
            for (label, minutes) in [
                ("30 min", 30),
                ("45 min", 45),
                ("1 hour", 60),
                ("2 hours", 120),
            ] {
                if ui.button(label).clicked() {
                    delay = Some(minutes);
                }
            }
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("Custom");
            ui.add(
                egui::DragValue::new(&mut self.hours)
                    .range(0..=99)
                    .suffix(" h"),
            );
            ui.add(
                egui::DragValue::new(&mut self.minutes)
                    .range(0..=59)
                    .suffix(" min"),
            );
            let minutes = u16::from(self.hours) * 60 + u16::from(self.minutes);
            if ui
                .add_enabled(minutes > 0, egui::Button::new("Set alarm"))
                .clicked()
            {
                delay = Some(minutes);
            }
        });
        if let Some(minutes) = delay {
            self.alarm = Some(Alarm {
                deadline: SystemTime::now() + Duration::from_secs(u64::from(minutes) * 60),
                minutes,
            });
            self.elapsed = None;
            ui.ctx().request_repaint();
        }
        delay.is_some()
    }

    pub fn paint_alarm(&self, ui: &egui::Ui, video: Rect) {
        let Some(minutes) = self.elapsed else { return };
        let scale = (video.width() / 300.0)
            .min(video.height() / 220.0)
            .clamp(0.48, 1.0);
        let painter = ui.painter();
        let title =
            painter.layout_no_wrap("Alarm".into(), FontId::proportional(42.0 * scale), WHITE);
        let detail_color = Color32::from_gray(216);
        let detail = painter.layout_no_wrap(
            format!("Playback paused · {minutes} min"),
            FontId::proportional(18.0 * scale),
            detail_color,
        );
        let size = vec2(
            title.size().x.max(detail.size().x) + 56.0 * scale,
            title.size().y + detail.size().y + 116.0 * scale,
        );
        let card = Rect::from_center_size(video.center(), size);
        painter.rect_filled(card, 15.0, PANEL_BACKGROUND);
        painter.rect_stroke(
            card,
            15.0,
            Stroke::new(1.0, PANEL_BORDER),
            StrokeKind::Inside,
        );
        let badge = pos2(card.center().x, card.top() + 48.0 * scale);
        draw_scaled(painter, badge, Icon::Alarm, WHITE, 1.9 * scale);
        let top = badge.y + 39.0 * scale;
        let centered_x = |width| card.center().x - width * 0.5;
        let detail_top = top + title.size().y + 6.0 * scale;
        painter.galley(pos2(centered_x(title.size().x), top), title, WHITE);
        painter.galley(
            pos2(centered_x(detail.size().x), detail_top),
            detail,
            detail_color,
        );
    }
}

fn remaining_text(duration: f64, position: f64) -> String {
    let seconds = (duration - position.max(0.0)).max(0.0).ceil() as u64;
    let total_hours = duration.ceil() as u64 / 3600;
    if total_hours == 0 {
        format!("−{:02}:{:02}", seconds / 60, seconds % 60)
    } else {
        let width = total_hours.to_string().len();
        format!(
            "−{:0width$}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

#[cfg(test)]
#[test]
fn countdown_rounds_up_and_keeps_its_width_across_hour_boundaries() {
    assert_eq!(remaining_text(65.0, 4.7), "−01:01");
    assert_eq!(remaining_text(65.0, 65.2), "−00:00");
    assert_eq!(remaining_text(3605.0, 4.0), "−1:00:01");
    assert_eq!(remaining_text(3605.0, 6.0), "−0:59:59");
}

fn local_time(epoch: u64) -> Option<String> {
    let epoch = libc::time_t::try_from(epoch).ok()?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r writes a tm to the supplied output on success.
    let local = unsafe { libc::localtime_r(&epoch, local.as_mut_ptr()).as_ref() }?;
    Some(format!("{:02}:{:02}", local.tm_hour, local.tm_min))
}
