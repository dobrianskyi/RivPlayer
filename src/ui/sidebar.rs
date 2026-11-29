use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::mpsc,
};

use anyhow::Result;
use eframe::egui::{self, Color32, Stroke};

use super::{
    controls::PANEL_SELECTION,
    file_manager, learning,
    library::{DEFAULT_PLAYLIST, Entry, Library, List, Playlist},
    library_rows::{Edit, MenuState, Rows},
    overlays::TimeAction,
    preferences::{SidebarView, Tab, TimeDisplay},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueItem {
    pub playlist: i64,
    pub item: i64,
}

pub enum Action {
    Open(PathBuf, Option<QueueItem>),
    AddFiles,
    Forget(PathBuf),
    ForgetAll,
    Subtitle(learning::Command),
    Time(TimeAction),
}

#[derive(Default)]
struct PlaylistNameEdit {
    name: String,
    playlist: Option<i64>,
}

pub struct Sidebar {
    pub open: bool,
    pub db: Library,
    tab: Tab,
    playlists: Vec<Playlist>,
    selected: i64,
    entries: Vec<Entry>,
    favorites: HashSet<PathBuf>,
    words: Vec<(String, String, String)>,
    rows: Rows,
    dirty: bool,
    name_edit: Option<PlaylistNameEdit>,
    edit_focused: bool,
    queue_availability: Option<(QueueItem, u64, (bool, bool))>,
    reveal_error: (mpsc::Sender<String>, mpsc::Receiver<String>),
    pub error: Option<String>,
}

impl Sidebar {
    pub fn new(ctx: egui::Context, db: Library, error: Option<String>) -> Result<Self> {
        let view = db.sidebar_view()?;
        Ok(Self {
            db,
            error,
            open: view.open,
            tab: view.tab,
            playlists: Vec::new(),
            selected: view.playlist,
            entries: Vec::new(),
            favorites: HashSet::new(),
            words: Vec::new(),
            rows: Rows::new(ctx),
            dirty: true,
            name_edit: None,
            edit_focused: false,
            queue_availability: None,
            reveal_error: mpsc::channel(),
        })
    }

    pub fn editing(&self) -> bool {
        self.open && (self.edit_focused || self.rows.dragging())
    }

    pub fn toggle_open(&mut self) {
        self.open = !self.open;
        self.name_edit = None;
        self.rows.cancel();
        self.save_view();
    }

    pub fn subtitles_open(&self) -> bool {
        self.open && self.tab == Tab::Subtitles
    }

    pub fn open_subtitles(&mut self) {
        self.open = true;
        self.tab = Tab::Subtitles;
        self.name_edit = None;
        self.rows.cancel();
        self.dirty = true;
        self.save_view();
    }

    pub fn save_word(&mut self, word: &str, meaning: &str, sentence: &str) -> Result<()> {
        self.db.save_word(word, meaning, sentence)?;
        self.dirty = true;
        Ok(())
    }

    pub fn drop_tab(&self) -> Option<Tab> {
        (self.open && matches!(self.tab, Tab::Playlist | Tab::Favorites)).then_some(self.tab)
    }

    pub fn add_favorites(&mut self, files: &[PathBuf]) {
        let result = self.db.add_favorites(files.iter().map(PathBuf::as_path));
        self.record(result);
    }

    pub fn save(
        &mut self,
        path: &Path,
        time: f64,
        duration: Option<f64>,
        done: bool,
        cover: Option<&[u8]>,
    ) {
        let result = self.db.save(path, time, duration, done, cover);
        self.record(result);
    }

    pub fn enqueue(&mut self, paths: &[PathBuf]) -> Result<Option<QueueItem>> {
        let playlist = self.selected;
        let first = self.db.append(playlist, paths)?;
        let prior = self.view();
        self.open = true;
        self.tab = Tab::Playlist;
        self.dirty = true;
        if self.view() != prior {
            self.save_view();
        }
        Ok(first.map(|item| QueueItem { playlist, item }))
    }

    pub fn adjacent(
        &self,
        current: QueueItem,
        forward: bool,
    ) -> Result<Option<(PathBuf, QueueItem)>> {
        Ok(self
            .db
            .adjacent_playlist_item(current.playlist, current.item, forward)?
            .map(|(path, item)| {
                (
                    path,
                    QueueItem {
                        playlist: current.playlist,
                        item,
                    },
                )
            }))
    }

    pub fn queue_availability(&mut self, current: Option<QueueItem>) -> Result<(bool, bool)> {
        let Some(current) = current else {
            return Ok((false, false));
        };
        let revision = self.db.revision();
        if let Some((last, cached, available)) = self.queue_availability
            && current == last
            && revision == cached
        {
            return Ok(available);
        }
        let available = (
            self.adjacent(current, true)?.is_some(),
            self.adjacent(current, false)?.is_some(),
        );
        self.queue_availability = Some((current, revision, available));
        Ok(available)
    }

    fn record(&mut self, result: Result<()>) {
        match result {
            Ok(()) => self.dirty = true,
            Err(err) => self.error = Some(format!("{err:#}")),
        }
    }

    fn view(&self) -> SidebarView {
        SidebarView {
            open: self.open,
            tab: self.tab,
            playlist: self.selected,
        }
    }

    fn save_view(&mut self) {
        if let Err(err) = self.db.save_sidebar_view(self.view()) {
            self.error = Some(format!("Saving library view · {err:#}"));
        }
    }

    fn list(&self) -> List {
        match self.tab {
            Tab::History | Tab::Words | Tab::Subtitles => List::History,
            Tab::Playlist => List::Playlist(self.selected),
            Tab::Favorites => List::Favorites,
        }
    }

    fn refresh(&mut self) -> Result<()> {
        if self.tab == Tab::Words {
            self.words = self.db.words()?;
            self.dirty = false;
            return Ok(());
        }
        self.playlists = self.db.playlists()?;
        if self
            .playlists
            .iter()
            .all(|playlist| playlist.id != self.selected)
        {
            self.selected = DEFAULT_PLAYLIST;
        }
        self.entries = self.db.entries(self.list())?;
        self.favorites = self.db.favorite_paths()?;
        self.dirty = false;
        Ok(())
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        playing: Option<(&Path, Option<QueueItem>)>,
        time_display: TimeDisplay,
        drop_hovered: bool,
        subtitles: impl FnOnce(&mut egui::Ui) -> Option<learning::Command>,
    ) -> Option<Action> {
        let previous_view = self.view();
        self.edit_focused = false;
        if let Some(error) = self.reveal_error.1.try_iter().last() {
            self.error = Some(error);
        }
        match self.rows.ingest(ui.ctx(), &self.db) {
            Ok(changed) => self.dirty |= changed,
            Err(err) => self.error = Some(format!("{err:#}")),
        }
        if self.dirty
            && let Err(err) = self.refresh()
        {
            self.error = Some(format!("{err:#}"));
        }
        let background = if drop_hovered {
            Color32::from_gray(30)
        } else {
            Color32::from_gray(17)
        };
        ui.painter().rect_filled(rect, 0.0, background);
        ui.painter().vline(
            rect.left(),
            rect.y_range(),
            Stroke::new(1.0, Color32::from_gray(44)),
        );
        let action = ui
            .scope_builder(egui::UiBuilder::new().max_rect(rect.shrink(12.0)), |ui| {
                ui.set_clip_rect(rect);
                ui.visuals_mut().selection.bg_fill = PANEL_SELECTION;
                ui.visuals_mut().selection.stroke.color = Color32::WHITE;
                let mut action = None;
                let prior = self.tab;
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::History, "History");
                    ui.selectable_value(&mut self.tab, Tab::Playlist, "Playlist");
                    ui.selectable_value(&mut self.tab, Tab::Favorites, "Favorites");
                    ui.selectable_value(&mut self.tab, Tab::Subtitles, "Subtitles");
                    ui.selectable_value(&mut self.tab, Tab::Words, "Words");
                });
                if self.tab != prior {
                    self.name_edit = None;
                    self.dirty = true;
                }
                ui.add_space(8.0);
                if self.tab == Tab::Subtitles {
                    self.rows.cancel();
                    return subtitles(ui).map(Action::Subtitle);
                }
                if self.tab == Tab::Playlist {
                    action = action.or(self.playlist_controls(ui));
                    ui.add_space(8.0);
                }
                if self.dirty
                    && let Err(err) = self.refresh()
                {
                    self.error = Some(format!("{err:#}"));
                }
                if let Some(error) = &self.error {
                    ui.colored_label(Color32::LIGHT_RED, error);
                }
                if self.tab == Tab::Words {
                    self.rows.cancel();
                    if self.words.is_empty() {
                        ui.weak("Right-click an English subtitle word in Language learning to save it here.");
                    }
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let mut previous = ("","");
                        for (word, meaning, sentence) in &self.words {
                            if word != previous.0 {
                                ui.separator();
                                ui.strong(word);
                            }
                            if (word.as_str(), meaning.as_str()) != previous {
                                ui.label(meaning);
                                previous = (word,meaning);
                            }
                            ui.label(egui::RichText::new(sentence).italics());
                        }
                    });
                    return None;
                }
                if self.entries.is_empty() {
                    self.rows.cancel();
                    ui.weak(match self.tab {
                        Tab::History => "Recently played files appear here.",
                        Tab::Playlist => "Drop files or folders here, or choose Add Files.",
                        Tab::Favorites => "Drop files or folders here to add favorites.",
                        Tab::Subtitles | Tab::Words => unreachable!(),
                    });
                    return action;
                }
                let list = self.list();
                let selected = playing.and_then(|(current, queue)| {
                    queue
                        .filter(|entry| list == List::Playlist(entry.playlist))
                        .map(|entry| entry.item)
                        .or_else(|| {
                            self.entries
                                .iter()
                                .find(|entry| entry.path == current)
                                .map(|entry| entry.id)
                        })
                });
                if let Some(edit) = self.rows.show(
                    ui,
                    list,
                    &self.entries,
                    selected,
                    MenuState {
                        favorites: &self.favorites,
                        time_display,
                    },
                    &self.db,
                ) {
                    action = action.or(self.apply(edit, list, ui.ctx()));
                    ui.ctx().request_repaint();
                }
                action
            })
            .inner;
        if self.view() != previous_view {
            self.save_view();
        }
        action
    }

    fn apply(&mut self, edit: Edit, list: List, ctx: &egui::Context) -> Option<Action> {
        let result = match edit {
            Edit::Clear => {
                let result = match list {
                    List::History => self.db.clear_history(),
                    List::Playlist(id) => self.db.clear_playlist(id),
                    List::Favorites => return None,
                };
                let cleared = result.is_ok();
                if cleared {
                    self.entries.clear();
                    self.rows.cancel();
                }
                self.record(result);
                return (cleared && list == List::History).then_some(Action::ForgetAll);
            }
            Edit::Time(action) => return Some(Action::Time(action)),
            Edit::Open(id, path) => {
                let queue = match list {
                    List::Playlist(playlist) => Some(QueueItem { playlist, item: id }),
                    _ => None,
                };
                return Some(Action::Open(path, queue));
            }
            Edit::Reveal(path) => {
                let errors = self.reveal_error.0.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    if let Err(error) = file_manager::reveal(&path) {
                        let _ = errors.send(format!("{error:#}"));
                        ctx.request_repaint();
                    }
                });
                return None;
            }
            Edit::Remove(id, path) => match list {
                List::History => {
                    let result = self.db.remove_history(id);
                    let action = result.is_ok().then_some(Action::Forget(path));
                    self.record(result);
                    return action;
                }
                List::Playlist(_) => self.db.remove_item(id),
                List::Favorites => self.db.set_favorite(&path, false),
            },
            Edit::Favorite(path, enabled) => self.db.set_favorite(&path, enabled),
            Edit::AddToPlaylist(path) => self.db.append(self.selected, &[path]).map(|_| ()),
            Edit::Reorder(id, before) => self.db.reorder(list, id, before),
        };
        self.record(result);
        None
    }

    fn playlist_controls(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let prior = self.selected;
        let (add_files, create) = ui
            .horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("open-playlist")
                    .selected_text("Open")
                    .width(63.0)
                    .show_ui(ui, |ui| {
                        for playlist in &self.playlists {
                            ui.selectable_value(&mut self.selected, playlist.id, &playlist.name);
                        }
                    });
                (
                    ui.button("Add Files").clicked(),
                    ui.button("Create").clicked(),
                )
            })
            .inner;
        if self.selected != prior {
            self.name_edit = None;
            self.dirty = true;
        }

        let name = self
            .playlists
            .iter()
            .find(|p| p.id == self.selected)
            .map_or("Default Playlist", |p| p.name.as_str());
        ui.add_space(5.0);
        let (rename, delete) = ui
            .allocate_ui_with_layout(
                egui::vec2(ui.available_width(), ui.spacing().interact_size.y),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    let mut commands = (false, false);
                    if self.selected != DEFAULT_PLAYLIST {
                        let menu = ui.menu_button("…", |ui| {
                            let rename = ui.button("Rename…").clicked();
                            let delete = ui.button("Delete Playlist").clicked();
                            if rename || delete {
                                ui.close();
                            }
                            (rename, delete)
                        });
                        menu.response.on_hover_text("Playlist actions");
                        commands = menu.inner.unwrap_or_default();
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(name).strong()).truncate());
                    });
                    commands
                },
            )
            .inner;
        if create {
            self.name_edit = Some(PlaylistNameEdit::default());
        }
        if rename {
            self.name_edit = Some(PlaylistNameEdit {
                name: name.to_owned(),
                playlist: Some(self.selected),
            });
        }
        if delete {
            let result = self.db.remove_playlist(self.selected);
            if result.is_ok() {
                self.selected = DEFAULT_PLAYLIST;
                self.name_edit = None;
            }
            self.record(result);
        }
        self.playlist_name_editor(ui, create || rename);
        add_files.then_some(Action::AddFiles)
    }

    fn playlist_name_editor(&mut self, ui: &mut egui::Ui, focus: bool) {
        let Some(edit) = &mut self.name_edit else {
            return;
        };
        let (confirmed, cancelled) = ui
            .horizontal_wrapped(|ui| {
                let input = ui.add(
                    egui::TextEdit::singleline(&mut edit.name)
                        .id_salt("playlist-name")
                        .hint_text("Playlist name")
                        .desired_width(128.0),
                );
                if focus {
                    input.request_focus();
                }
                self.edit_focused = input.has_focus();
                let label = if edit.playlist.is_some() {
                    "Save"
                } else {
                    "Create"
                };
                let confirmed = ui
                    .add_enabled(!edit.name.trim().is_empty(), egui::Button::new(label))
                    .clicked()
                    || (input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                let cancelled =
                    ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
                (confirmed, cancelled)
            })
            .inner;
        if cancelled {
            self.name_edit = None;
        } else if confirmed && !edit.name.trim().is_empty() {
            let name = edit.name.trim();
            let result = if let Some(id) = edit.playlist {
                self.db.rename(id, name)
            } else {
                self.db.create(name).map(|id| self.selected = id)
            };
            if result.is_ok() {
                self.name_edit = None;
            }
            self.record(result);
        }
    }
}
