use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, Frame, Id, Stroke, vec2};
use rivplayer::engine::{Captions, Cue, Player, save_cue_edit};

use super::controls::{PANEL_BACKGROUND, PANEL_BORDER};

pub struct Editor {
    track: Captions,
    sidecar: Option<PathBuf>,
    index: usize,
    originals: Vec<Cue>,
    text: String,
    focus: bool,
    error: Option<String>,
}

pub enum Outcome {
    Close,
    Saved(PathBuf),
}

impl Editor {
    pub fn new(player: &Player, track: Captions, index: usize) -> Option<Self> {
        let original = player.cues(track).get(index)?.clone();
        Some(Self {
            track,
            sidecar: (track == Captions::Sidecar)
                .then(|| player.sidecar_path().map(Path::to_owned))
                .flatten(),
            index,
            text: original.text.clone(),
            originals: vec![original],
            focus: true,
            error: None,
        })
    }

    pub fn show(&mut self, ctx: &egui::Context, video: &Path, player: &Player) -> Option<Outcome> {
        let size = ctx.content_rect().size();
        let width = (size.x - 56.0).clamp(120.0, 460.0);
        let id = Id::unique("edit-subtitle");
        let cues = player.cues(self.track);
        let response = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).default_size(vec2(width, 181.0)))
            .backdrop_color(Color32::from_black_alpha(142))
            .frame(
                Frame::new()
                    .fill(PANEL_BACKGROUND)
                    .stroke(Stroke::new(1.0, PANEL_BORDER))
                    .corner_radius(13.0)
                    .inner_margin(16.0),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.heading("Edit subtitle");
                ui.add_space(6.0);
                let edit = egui::ScrollArea::vertical()
                    .id_salt("subtitle-editor-text")
                    .max_height((size.y - 200.0).clamp(42.0, 250.0))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.text)
                                .id(id.with("text"))
                                .desired_width(f32::INFINITY)
                                .desired_rows(4),
                        )
                    })
                    .inner;
                if std::mem::take(&mut self.focus) {
                    edit.request_focus();
                }
                if edit.changed() {
                    self.error = None;
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let next = cues.get(self.index + self.originals.len());
                    let merge =
                        ui.add_enabled(next.is_some(), egui::Button::new("Merge with next"));
                    if let Some(next) = next
                        && merge.on_hover_text(&next.text).clicked()
                    {
                        self.text.truncate(self.text.trim_end().len());
                        if !self.text.is_empty() {
                            self.text.push(' ');
                        }
                        self.text.push_str(&next.text);
                        self.originals.push(next.clone());
                        self.error = None;
                    }
                    if self.originals.len() > 1 {
                        ui.weak(format!("{} lines selected", self.originals.len()));
                    }
                });
                if let Some(error) = &self.error {
                    ui.colored_label(Color32::LIGHT_RED, error);
                }
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let save = ui.add_enabled(
                        !self.text.trim().is_empty()
                            && (self.originals.len() > 1
                                || self.text.trim() != self.originals[0].text),
                        egui::Button::new("Save"),
                    );
                    if save.clicked() {
                        let range = self.index..self.index + self.originals.len();
                        if cues.get(range.clone()) != Some(self.originals.as_slice())
                            || (self.track == Captions::Sidecar
                                && player.sidecar_path() != self.sidecar.as_deref())
                        {
                            self.error = Some("The selected subtitles have changed.".into());
                        } else {
                            match save_cue_edit(
                                video,
                                self.sidecar.as_deref(),
                                cues,
                                range,
                                &self.text,
                            ) {
                                Ok(path) => return Some(Outcome::Saved(path)),
                                Err(error) => self.error = Some(format!("{error:#}")),
                            }
                        }
                    }
                    ui.button("Cancel").clicked().then_some(Outcome::Close)
                })
                .inner
            });
        let close = response.should_close();
        response.inner.or(close.then_some(Outcome::Close))
    }
}
