use std::{
    ffi::OsString,
    fs,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use super::preferences::{
    ClickAction, ClockSize, MediaSettings, MouseSettings, OriginalSubtitles, OverlayPlacement,
    OverlayPosition, PlaybackSettings, SidebarView, SubtitleChoice, Tab, TimeDisplay,
    WHEEL_SEEK_RANGE,
};
use super::subtitle_translation::{Engine, Language};

pub struct Library(Connection);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecoderSettings {
    pub mode: rivplayer::engine::DecodeMode,
    pub node: Option<u16>,
    pub direct: bool,
}

pub const DEFAULT_PLAYLIST: i64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum List {
    History,
    Playlist(i64),
    Favorites,
}

pub struct Entry {
    pub id: i64,
    pub path: PathBuf,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub finished: bool,
    pub has_cover: bool,
}

pub struct Playlist {
    pub id: i64,
    pub name: String,
}

impl Library {
    pub fn open_for_startup() -> Result<(Self, Option<String>)> {
        match Self::open() {
            Ok(db) => Ok((db, None)),
            Err(err) if Self::is_busy(&err) => Err(err),
            Err(err) => Ok((
                Self::temporary()?,
                Some(format!("Temporary library · {err:#}")),
            )),
        }
    }

    pub fn is_busy(err: &anyhow::Error) -> bool {
        matches!(
            err.downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked),
        )
    }

    fn path() -> Result<PathBuf> {
        let data = super::data_home()?;
        let path = data.join("rivplayer/library.sqlite3");
        let legacy = data.join("rvideoplayer/library.sqlite3");
        if !path.try_exists()? && legacy.try_exists()? {
            return Ok(legacy);
        }
        Ok(path)
    }

    fn open() -> Result<Self> {
        let path = Self::path()?;
        fs::create_dir_all(path.parent().context("Missing library directory")?)?;
        Self::init(Connection::open(path)?)
    }

    pub fn startup_hardware_acceleration() -> Result<bool> {
        let path = Self::path()?;
        if !path.try_exists()? {
            return Ok(true);
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_millis(80))?;
        Self::read_hardware_acceleration(&db)
    }

    fn read_hardware_acceleration(db: &Connection) -> Result<bool> {
        let has_preference: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('ui_preferences')
                            WHERE name='hardware_acceleration')",
            [],
            |row| row.get(0),
        )?;
        if !has_preference {
            return Ok(true);
        }
        Ok(db
            .query_row(
                "SELECT hardware_acceleration FROM ui_preferences WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(true))
    }

    pub fn legacy_translation(
        &self,
        engine: Engine,
        target: Language,
        source: &str,
    ) -> Result<Option<String>> {
        Ok(self.0.query_row("SELECT translated FROM cue_translations WHERE engine=?1 AND target=?2 AND source=?3",
            params![engine.name(),target.name(),source],|row|row.get(0)).optional()?)
    }

    pub fn save_word(&self, word: &str, translation: &str, sentence: &str) -> Result<()> {
        self.0.execute(
            "INSERT OR IGNORE INTO study_words(word,translation,sentence) VALUES (?1,?2,?3)",
            params![word, translation, sentence],
        )?;
        Ok(())
    }

    pub fn delete_word(&self, word: &str) -> Result<()> {
        self.0
            .execute("DELETE FROM study_words WHERE word=?1", [word])?;
        Ok(())
    }

    pub fn words(&self) -> Result<Vec<(String, String, String)>> {
        let mut query = self.0.prepare(
            "SELECT word,translation,sentence FROM study_words ORDER BY word,translation,rowid",
        )?;
        Ok(query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn decoder(&self) -> Result<DecoderSettings> {
        use rivplayer::engine::DecodeMode::*;
        Ok(self.0.query_row(
            "SELECT decode_mode,render_node,direct_video FROM ui_preferences WHERE id=1",
            [],
            |row| {
                let mode = match row.get::<_, i64>(0)? {
                    1 => Software,
                    2 => Vaapi,
                    3 => Eco,
                    _ => Auto,
                };
                Ok(DecoderSettings {
                    mode,
                    node: row.get(1)?,
                    direct: row.get(2)?,
                })
            },
        )?)
    }

    pub fn save_decoder(&self, settings: DecoderSettings) -> Result<()> {
        use rivplayer::engine::DecodeMode::*;
        let id = match settings.mode {
            Auto => 0,
            Software => 1,
            Vaapi => 2,
            Eco => 3,
        };
        self.0.execute(
            "UPDATE ui_preferences SET decode_mode=?1, render_node=?2, direct_video=?3 WHERE id=1",
            params![id, settings.node, settings.direct],
        )?;
        Ok(())
    }

    pub fn hardware_acceleration(&self) -> Result<bool> {
        Self::read_hardware_acceleration(&self.0)
    }

    pub fn save_hardware_acceleration(&self, enabled: bool) -> Result<()> {
        self.0.execute(
            "UPDATE ui_preferences SET hardware_acceleration=?1 WHERE id=1",
            [enabled],
        )?;
        Ok(())
    }

    pub fn temporary() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn create_tables(db: &Connection) -> Result<()> {
        db.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS cue_translations (engine TEXT NOT NULL, target TEXT NOT NULL, source TEXT NOT NULL, translated TEXT NOT NULL, PRIMARY KEY(engine,target,source));
             CREATE TABLE IF NOT EXISTS study_words (word TEXT NOT NULL, translation TEXT NOT NULL, sentence TEXT NOT NULL, PRIMARY KEY(word,sentence));
             CREATE TABLE IF NOT EXISTS history (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 path BLOB NOT NULL UNIQUE,
                 position REAL NOT NULL,
                 duration REAL,
                 finished INTEGER NOT NULL,
                 touched INTEGER NOT NULL,
                 cover BLOB
             );
             CREATE TABLE IF NOT EXISTS playlists (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS items (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 playlist INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
                 ordinal INTEGER NOT NULL,
                 path BLOB NOT NULL
             );
             CREATE INDEX IF NOT EXISTS items_order ON items(playlist, ordinal, id);
             CREATE INDEX IF NOT EXISTS items_path ON items(path);
             CREATE TABLE IF NOT EXISTS playback_session (
                 id INTEGER PRIMARY KEY CHECK(id = 1),
                 history_id INTEGER REFERENCES history(id) ON DELETE SET NULL
             );
             INSERT OR IGNORE INTO playback_session (id, history_id)
                 VALUES (1, (SELECT id FROM history ORDER BY touched DESC, id DESC LIMIT 1));
             CREATE TABLE IF NOT EXISTS history_order (
                 history_id INTEGER PRIMARY KEY REFERENCES history(id) ON DELETE CASCADE,
                 ordinal INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS favorites (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 path BLOB NOT NULL UNIQUE,
                 ordinal INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS media_details (
                 path BLOB PRIMARY KEY,
                 duration REAL,
                 cover BLOB
             );
             CREATE TABLE IF NOT EXISTS ui_preferences (
                 id INTEGER PRIMARY KEY CHECK(id = 1),
                 sidebar_open INTEGER NOT NULL DEFAULT 0,
                 sidebar_tab INTEGER NOT NULL DEFAULT 0,
                 selected_playlist INTEGER NOT NULL DEFAULT 0,
                 single_click INTEGER NOT NULL DEFAULT 1,
                 double_click INTEGER NOT NULL DEFAULT 2,
                 wheel_seconds INTEGER NOT NULL DEFAULT 5
             );
             INSERT OR IGNORE INTO ui_preferences (id) VALUES (1);
             CREATE TABLE IF NOT EXISTS playback_preferences (
                 id INTEGER PRIMARY KEY CHECK(id = 1),
                 rate REAL NOT NULL DEFAULT 1,
                 volume REAL NOT NULL DEFAULT 1,
                 muted INTEGER NOT NULL DEFAULT 0,
                 voice INTEGER NOT NULL DEFAULT 0,
                 captions INTEGER NOT NULL DEFAULT 0,
                 follow INTEGER NOT NULL DEFAULT 1,
                 show_ab INTEGER NOT NULL DEFAULT 1
             );
             INSERT OR IGNORE INTO playback_preferences (id) VALUES (1);
             CREATE TABLE IF NOT EXISTS media_preferences (
                 path BLOB PRIMARY KEY,
                 subtitle_kind INTEGER NOT NULL,
                 subtitle_track INTEGER,
                 subtitle_path BLOB,
                 video_track INTEGER,
                 audio_track INTEGER,
                 loop_a REAL,
                 loop_b REAL
             );",
        )?;
        Ok(())
    }
    fn migrate(db: &mut Connection) -> Result<()> {
        let schema = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (table, column, definition) in [
            (
                "ui_preferences",
                "decode_mode",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("ui_preferences", "render_node", "INTEGER"),
            (
                "ui_preferences",
                "direct_video",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "ui_preferences",
                "hardware_acceleration",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "playback_preferences",
                "show_ab",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "playback_preferences",
                "loop_media",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "playback_preferences",
                "loop_mode",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "playback_preferences",
                "show_clock",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "playback_preferences",
                "show_time_remaining",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "playback_preferences",
                "clock_size",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "playback_preferences",
                "translation_enabled",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "playback_preferences",
                "condense",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "playback_preferences",
                "study",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("playback_preferences", "dual", "INTEGER NOT NULL DEFAULT 1"),
            (
                "playback_preferences",
                "grammar",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "playback_preferences",
                "keep_study_controls",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "media_preferences",
                "frequency_colors",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "media_preferences",
                "hide_frequency_legend",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "playback_preferences",
                "network_previews",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("media_preferences", "study", "INTEGER NOT NULL DEFAULT 0"),
            ("media_preferences", "clock_x", "REAL"),
            ("media_preferences", "clock_y", "REAL"),
            ("media_preferences", "caption_x", "REAL"),
            ("media_preferences", "caption_y", "REAL"),
            (
                "media_preferences",
                "clock_zoom",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "media_preferences",
                "caption_zoom",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("media_preferences", "external_audio_path", "BLOB"),
            ("media_preferences", "original_subtitle_track", "INTEGER"),
            ("media_preferences", "original_subtitle_path", "BLOB"),
        ] {
            let exists: bool = schema.query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
                [table, column],
                |row| row.get(0),
            )?;
            if !exists {
                schema.execute(
                    &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
                    [],
                )?;
                if table == "media_preferences" && column == "study" {
                    // The old global switch can be attributed only to the last open video.
                    schema.execute(
                        "INSERT INTO media_preferences(path, subtitle_kind, study)
                         SELECT h.path, 0, 1 FROM playback_session s JOIN history h ON h.id=s.history_id
                         WHERE s.id=1 AND (SELECT study FROM playback_preferences WHERE id=1)
                         ON CONFLICT(path) DO UPDATE SET study=1",
                        [],
                    )?;
                }
                if column == "loop_mode" {
                    schema.execute(
                        "UPDATE playback_preferences SET loop_mode = CASE
                            WHEN loop_media = 0 THEN 0
                            WHEN show_ab = 0 THEN 1
                            ELSE 3 END",
                        [],
                    )?;
                }
            }
        }
        schema.commit()?;
        Ok(())
    }
    fn init(mut db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_millis(80))?;
        // Positions and settings are saved from the UI thread. A write-ahead
        // log with NORMAL sync commits without waiting for the disk and stays
        // consistent after a crash; only the last few writes can be lost.
        let _: String = db.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        Self::create_tables(&db)?;
        Self::migrate(&mut db)?;
        for table in ["history", "items", "favorites"] {
            db.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS {table}_prune_details AFTER DELETE ON {table}
                 BEGIN
                     DELETE FROM media_details WHERE path = OLD.path
                         AND NOT EXISTS (SELECT 1 FROM history WHERE path = OLD.path)
                         AND NOT EXISTS (SELECT 1 FROM items WHERE path = OLD.path)
                         AND NOT EXISTS (SELECT 1 FROM favorites WHERE path = OLD.path);
                 END;"
            ))?;
        }
        db.execute(
            "INSERT OR IGNORE INTO playlists (id, name) VALUES (?1, 'Default Playlist')",
            [DEFAULT_PLAYLIST],
        )?;
        Ok(Self(db))
    }

    pub fn sidebar_view(&self) -> Result<SidebarView> {
        Ok(self.0.query_row(
            "SELECT sidebar_open, sidebar_tab,
                    COALESCE((SELECT id FROM playlists WHERE id = selected_playlist), 0)
             FROM ui_preferences WHERE id = 1",
            [],
            |row| {
                Ok(SidebarView {
                    open: row.get(0)?,
                    tab: match row.get(1)? {
                        1_i64 => Tab::Playlist,
                        2 => Tab::Favorites,
                        3 => Tab::Subtitles,
                        4 => Tab::Words,
                        _ => Tab::History,
                    },
                    playlist: row.get(2)?,
                })
            },
        )?)
    }

    pub fn playback_settings(&self) -> Result<PlaybackSettings> {
        Ok(self.0.query_row(
            "SELECT rate, volume, muted, voice, captions, follow, loop_mode, show_clock, clock_size, show_time_remaining,
                    translation_enabled, condense, dual, grammar, keep_study_controls, network_previews
             FROM playback_preferences WHERE id = 1",
            [],
            |row| {
                let rate: f64 = row.get(0)?;
                let volume: f32 = row.get(1)?;
                let loop_mode: i64 = row.get(6)?;
                Ok(PlaybackSettings {
                    rate: if (0.25..=2.0).contains(&rate) {
                        rate
                    } else {
                        1.0
                    },
                    volume: if (0.0..=2.0).contains(&volume) {
                        volume
                    } else {
                        1.0
                    },
                    muted: row.get(2)?,
                    voice: row.get(3)?,
                    captions: row.get(4)?,
                    translation_enabled: row.get(10)?,
                    condense: row.get(11)?,
                    dual: row.get(12)?, grammar: row.get(13)?,
                    keep_study_controls: row.get(14)?,
                    network_previews: row.get(15)?,
                    follow: row.get(5)?,
                    loop_video: matches!(loop_mode, 1 | 3),
                    show_ab: matches!(loop_mode, 2 | 3),
                    time: TimeDisplay {
                        show_clock: row.get(7)?,
                        show_remaining: row.get(9)?,
                        clock_size: match row.get(8)? {
                            0_i64 => ClockSize::Small,
                            2 => ClockSize::Large,
                            _ => ClockSize::Medium,
                        },
                    },
                })
            },
        )?)
    }

    pub fn save_playback_settings(&self, settings: PlaybackSettings) -> Result<()> {
        let loop_mode = u8::from(settings.loop_video) | (u8::from(settings.show_ab) << 1);
        self.0.execute(
            "UPDATE playback_preferences SET rate=?1, volume=?2, muted=?3, voice=?4, captions=?5, follow=?6, loop_mode=?7,
                    show_clock=?8, clock_size=?9, show_time_remaining=?10, translation_enabled=?11, condense=?12, dual=?13, grammar=?14, keep_study_controls=?15, network_previews=?16 WHERE id=1",
            params![settings.rate, settings.volume, settings.muted, settings.voice, settings.captions, settings.follow,
                    loop_mode, settings.time.show_clock, settings.time.clock_size as u8, settings.time.show_remaining,
                    settings.translation_enabled, settings.condense,settings.dual,settings.grammar, settings.keep_study_controls, settings.network_previews],
        )?;
        Ok(())
    }

    pub fn media_settings(&self, path: &Path) -> Result<MediaSettings> {
        Ok(self.0.query_row(
            "SELECT subtitle_kind, subtitle_track, subtitle_path, loop_a, loop_b, video_track, audio_track,
                    clock_x, clock_y, caption_x, caption_y, external_audio_path, clock_zoom, caption_zoom,
                    original_subtitle_track, original_subtitle_path, study, frequency_colors, hide_frequency_legend
             FROM media_preferences WHERE path=?1",
            [path.as_os_str().as_bytes()],
            |row| {
                let a: Option<f64> = row.get(3)?;
                let b: Option<f64> = row.get(4)?;
                let a = a.filter(|a| a.is_finite() && *a >= 0.0);
                Ok(MediaSettings {
                    study: row.get(16)?,
                    frequency_colors: row.get(17)?,
                    hide_frequency_legend: row.get(18)?,
                    subtitles: match row.get(0)? {
                        1_i64 => row.get::<_, Option<u32>>(1)?.map_or(SubtitleChoice::Auto, SubtitleChoice::Embedded),
                        2 => SubtitleChoice::Sidecar(row.get::<_, Option<Vec<u8>>>(2)?.map(load_path)),
                        _ => SubtitleChoice::Auto,
                    },
                    original_subtitles: if let Some(track) = row.get(14)? {
                        Some(OriginalSubtitles::Embedded(track))
                    } else {
                        row.get::<_, Option<Vec<u8>>>(15)?.map(load_path).map(OriginalSubtitles::Sidecar)
                    },
                    a,
                    b: b.filter(|b| b.is_finite() && *b >= 0.0 && a.is_none_or(|a| *b - a >= 0.08)),
                    video: row.get(5)?,
                    audio: row.get(6)?,
                    external_audio: row.get::<_, Option<Vec<u8>>>(11)?.map(load_path),
                    clock: OverlayPlacement {
                        position: overlay_position(row.get(7)?, row.get(8)?),
                        zoom: overlay_zoom(row.get(12)?),
                    },
                    caption: OverlayPlacement {
                        position: overlay_position(row.get(9)?, row.get(10)?),
                        zoom: overlay_zoom(row.get(13)?),
                    },
                })
            },
        ).optional()?.unwrap_or_default())
    }

    pub fn save_media_settings(&self, path: &Path, settings: &MediaSettings) -> Result<()> {
        let (kind, track, sidecar) = match &settings.subtitles {
            SubtitleChoice::Auto => (0, None, None),
            SubtitleChoice::Embedded(track) => (1, Some(*track), None),
            SubtitleChoice::Sidecar(path) => {
                (2, None, path.as_ref().map(|p| p.as_os_str().as_bytes()))
            }
        };
        let (original_track, original_path) = match &settings.original_subtitles {
            Some(OriginalSubtitles::Embedded(track)) => (Some(*track), None),
            Some(OriginalSubtitles::Sidecar(path)) => (None, Some(path.as_os_str().as_bytes())),
            None => (None, None),
        };
        self.0.execute(
            "INSERT INTO media_preferences(path, subtitle_kind, subtitle_track, subtitle_path, loop_a, loop_b, video_track, audio_track,
                                           clock_x, clock_y, caption_x, caption_y, external_audio_path, clock_zoom, caption_zoom,
                                           original_subtitle_track, original_subtitle_path, study, frequency_colors, hide_frequency_legend)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
             ON CONFLICT(path) DO UPDATE SET subtitle_kind=excluded.subtitle_kind, subtitle_track=excluded.subtitle_track,
                                             subtitle_path=excluded.subtitle_path, loop_a=excluded.loop_a, loop_b=excluded.loop_b,
                                             video_track=excluded.video_track, audio_track=excluded.audio_track,
                                             clock_x=excluded.clock_x, clock_y=excluded.clock_y,
                                             caption_x=excluded.caption_x, caption_y=excluded.caption_y,
                                             external_audio_path=excluded.external_audio_path,
                                             clock_zoom=excluded.clock_zoom, caption_zoom=excluded.caption_zoom,
                                             original_subtitle_track=excluded.original_subtitle_track,
                                             original_subtitle_path=excluded.original_subtitle_path, study=excluded.study, frequency_colors=excluded.frequency_colors, hide_frequency_legend=excluded.hide_frequency_legend",
             params![path.as_os_str().as_bytes(), kind, track, sidecar, settings.a, settings.b, settings.video, settings.audio,
                     settings.clock.position.map(|p| p.x), settings.clock.position.map(|p| p.y),
                     settings.caption.position.map(|p| p.x), settings.caption.position.map(|p| p.y),
                     settings.external_audio.as_ref().map(|p| p.as_os_str().as_bytes()),
                     settings.clock.zoom, settings.caption.zoom, original_track, original_path, settings.study, settings.frequency_colors, settings.hide_frequency_legend],
        )?;
        Ok(())
    }

    pub fn save_sidebar_view(&self, view: SidebarView) -> Result<()> {
        self.0.execute(
            "UPDATE ui_preferences SET sidebar_open = ?1, sidebar_tab = ?2,
                                      selected_playlist = ?3 WHERE id = 1",
            params![view.open, view.tab as u8, view.playlist],
        )?;
        Ok(())
    }

    pub fn mouse_settings(&self) -> Result<MouseSettings> {
        let defaults = MouseSettings::default();
        let action = |id: i64, default| {
            ClickAction::CHOICES
                .into_iter()
                .find(|a| *a as i64 == id)
                .unwrap_or(default)
        };
        Ok(self.0.query_row(
            "SELECT single_click, double_click, wheel_seconds FROM ui_preferences WHERE id = 1",
            [],
            |row| {
                Ok(MouseSettings {
                    single: action(row.get(0)?, defaults.single),
                    double: action(row.get(1)?, defaults.double),
                    wheel_seconds: u8::try_from(row.get::<_, i64>(2)?)
                        .ok()
                        .filter(|n| WHEEL_SEEK_RANGE.contains(n))
                        .unwrap_or(defaults.wheel_seconds),
                })
            },
        )?)
    }

    pub fn save_mouse_settings(&self, settings: MouseSettings) -> Result<()> {
        self.0.execute(
            "UPDATE ui_preferences SET single_click = ?1, double_click = ?2,
                                      wheel_seconds = ?3 WHERE id = 1",
            params![
                settings.single as u8,
                settings.double as u8,
                settings.wheel_seconds
            ],
        )?;
        Ok(())
    }

    pub fn last_video(&self) -> Result<Option<(PathBuf, f64)>> {
        Ok(self
            .0
            .query_row(
                "SELECT h.path, CASE WHEN h.finished THEN 0.0 ELSE h.position END
                 FROM playback_session s JOIN history h ON h.id = s.history_id WHERE s.id = 1",
                [],
                |row| Ok((load_path(row.get(0)?), row.get(1)?)),
            )
            .optional()?)
    }

    pub fn resume(&self, path: &Path) -> Result<f64> {
        Ok(self
            .0
            .query_row(
                "SELECT position FROM history WHERE path = ?1 AND finished = 0",
                [path.as_os_str().as_bytes()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0.0))
    }

    pub fn save(
        &self,
        path: &Path,
        position: f64,
        duration: Option<f64>,
        finished: bool,
        cover: Option<&[u8]>,
    ) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        let id: i64 = tx.query_row(
            "INSERT INTO history (path, position, duration, finished, touched)
             VALUES (?1, ?2, ?3, ?4, unixepoch('subsec') * 1000)
             ON CONFLICT(path) DO UPDATE SET position = excluded.position,
                 duration = COALESCE(excluded.duration, history.duration),
                 finished = excluded.finished, touched = excluded.touched
             RETURNING id",
            params![path.as_os_str().as_bytes(), position, duration, finished],
            |row| row.get(0),
        )?;
        tx.execute(
            "UPDATE playback_session SET history_id = ?1 WHERE id = 1",
            [id],
        )?;
        if cover.is_some() {
            save_details(&tx, path, duration, cover)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn entries(&self, list: List) -> Result<Vec<Entry>> {
        entries(&self.0, list)
    }

    pub fn revision(&self) -> u64 {
        self.0.total_changes()
    }

    pub fn adjacent_playlist_item(
        &self,
        playlist: i64,
        item: i64,
        forward: bool,
    ) -> Result<Option<(PathBuf, i64)>> {
        let (comparison, order) = if forward { (">", "ASC") } else { ("<", "DESC") };
        Ok(self.0.prepare_cached(&format!(
            "SELECT path, id FROM items WHERE playlist=?1
             AND (ordinal, id) {comparison} (SELECT ordinal, id FROM items WHERE playlist=?1 AND id=?2)
             ORDER BY ordinal {order}, id {order} LIMIT 1"
        ))?.query_row([playlist, item], |r| Ok((load_path(r.get(0)?), r.get(1)?))).optional()?)
    }

    pub fn favorite_paths(&self) -> Result<std::collections::HashSet<PathBuf>> {
        let mut query = self.0.prepare("SELECT path FROM favorites")?;
        Ok(query
            .query_map([], |r| Ok(load_path(r.get(0)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_favorite(&mut self, path: &Path, favorite: bool) -> Result<()> {
        if favorite {
            self.add_favorites(std::iter::once(path))
        } else {
            self.0.execute(
                "DELETE FROM favorites WHERE path = ?1",
                [path.as_os_str().as_bytes()],
            )?;
            Ok(())
        }
    }

    pub fn add_favorites<'a>(&mut self, paths: impl Iterator<Item = &'a Path>) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for path in paths {
            let path = path.as_os_str().as_bytes();
            tx.execute(
                "INSERT OR IGNORE INTO favorites (path, ordinal)
                 SELECT ?1, COALESCE(MAX(ordinal) + 1, 0) FROM favorites",
                [path],
            )?;
            tx.execute(
                "INSERT INTO media_details (path, duration, cover)
                 SELECT path, duration, cover FROM history WHERE path = ?1
                 ON CONFLICT(path) DO UPDATE SET
                     duration = COALESCE(media_details.duration, excluded.duration),
                     cover = COALESCE(media_details.cover, excluded.cover)",
                [path],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn save_details(
        &self,
        path: &Path,
        duration: Option<f64>,
        cover: Option<&[u8]>,
    ) -> Result<()> {
        save_details(&self.0, path, duration, cover)
    }

    pub fn cover(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        Ok(self.0.query_row(
            "SELECT COALESCE((SELECT cover FROM media_details WHERE path = ?1),
                                        (SELECT cover FROM history WHERE path = ?1))",
            [path.as_os_str().as_bytes()],
            |r| r.get(0),
        )?)
    }

    pub fn remove_history(&self, id: i64) -> Result<()> {
        self.0.execute("DELETE FROM history WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn clear_history(&self) -> Result<()> {
        self.0.execute("DELETE FROM history", [])?;
        Ok(())
    }

    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        let mut query = self
            .0
            .prepare("SELECT id, name FROM playlists ORDER BY id")?;
        Ok(query
            .query_map([], |r| {
                Ok(Playlist {
                    id: r.get(0)?,
                    name: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn create(&self, name: &str) -> Result<i64> {
        self.0
            .execute("INSERT INTO playlists (name) VALUES (?1)", [name])?;
        Ok(self.0.last_insert_rowid())
    }

    pub fn rename(&self, id: i64, name: &str) -> Result<()> {
        self.0.execute(
            "UPDATE playlists SET name = ?2 WHERE id = ?1 AND id <> ?3",
            params![id, name, DEFAULT_PLAYLIST],
        )?;
        Ok(())
    }

    pub fn remove_playlist(&self, id: i64) -> Result<()> {
        self.0.execute(
            "DELETE FROM playlists WHERE id = ?1 AND id <> ?2",
            params![id, DEFAULT_PLAYLIST],
        )?;
        Ok(())
    }

    pub fn clear_playlist(&self, id: i64) -> Result<()> {
        self.0
            .execute("DELETE FROM items WHERE playlist = ?1", [id])?;
        Ok(())
    }

    pub fn append(&mut self, playlist: i64, paths: &[PathBuf]) -> Result<Option<i64>> {
        let tx = self
            .0
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut first = None;
        for path in paths {
            tx.execute(
                "INSERT INTO items (playlist, ordinal, path)
                 SELECT ?1, COALESCE(MAX(ordinal) + 1, 0), ?2 FROM items WHERE playlist = ?1",
                params![playlist, path.as_os_str().as_bytes()],
            )?;
            first.get_or_insert(tx.last_insert_rowid());
        }
        tx.commit()?;
        Ok(first)
    }

    pub fn remove_item(&self, id: i64) -> Result<()> {
        self.0.execute("DELETE FROM items WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn reorder(&mut self, list: List, id: i64, before: Option<i64>) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut order: Vec<_> = entries(&tx, list)?
            .into_iter()
            .map(|entry| entry.id)
            .collect();
        let Some(index) = order.iter().position(|&entry| entry == id) else {
            return Ok(());
        };
        order.remove(index);
        let other = match before {
            None => order.len(),
            Some(before) => {
                let Some(index) = order.iter().position(|&entry| entry == before) else {
                    return Ok(());
                };
                index
            }
        };
        if index == other {
            return Ok(());
        }
        order.insert(other, id);
        let sql = match list {
            List::History => {
                "INSERT INTO history_order (history_id, ordinal) VALUES (?1, ?2)
                              ON CONFLICT(history_id) DO UPDATE SET ordinal = excluded.ordinal"
            }
            List::Playlist(_) => "UPDATE items SET ordinal = ?2 WHERE id = ?1",
            List::Favorites => "UPDATE favorites SET ordinal = ?2 WHERE id = ?1",
        };
        let mut update = tx.prepare(sql)?;
        for (ordinal, id) in order.into_iter().enumerate() {
            update.execute(params![id, ordinal as i64])?;
        }
        drop(update);
        tx.commit()?;
        Ok(())
    }
}

fn entries(db: &Connection, list: List) -> Result<Vec<Entry>> {
    let (sql, playlist) = match list {
        List::History => (
            "SELECT l.id, l.path, l.position, COALESCE(l.duration, m.duration),
                                  l.finished, COALESCE(m.cover, l.cover) IS NOT NULL
                           FROM history l LEFT JOIN media_details m ON m.path = l.path
                           LEFT JOIN history_order o ON o.history_id = l.id
                           ORDER BY o.ordinal IS NOT NULL, o.ordinal, l.touched DESC, l.id DESC",
            None,
        ),
        List::Playlist(id) => (
            "SELECT l.id, l.path, NULL, COALESCE(h.duration, m.duration),
                                       0, COALESCE(m.cover, h.cover) IS NOT NULL
                               FROM items l LEFT JOIN media_details m ON m.path = l.path
                               LEFT JOIN history h ON h.path = l.path
                               WHERE l.playlist = ?1 ORDER BY l.ordinal, l.id",
            Some(id),
        ),
        List::Favorites => (
            "SELECT l.id, l.path, NULL, COALESCE(h.duration, m.duration),
                                    0, COALESCE(m.cover, h.cover) IS NOT NULL
                            FROM favorites l LEFT JOIN media_details m ON m.path = l.path
                            LEFT JOIN history h ON h.path = l.path ORDER BY l.ordinal, l.id",
            None,
        ),
    };
    let mut query = db.prepare(sql)?;
    Ok(query
        .query_map(rusqlite::params_from_iter(playlist), |r| {
            Ok(Entry {
                id: r.get(0)?,
                path: load_path(r.get(1)?),
                position: r.get(2)?,
                duration: r.get(3)?,
                finished: r.get(4)?,
                has_cover: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn save_details(
    db: &Connection,
    path: &Path,
    duration: Option<f64>,
    cover: Option<&[u8]>,
) -> Result<()> {
    db.execute(
        "INSERT INTO media_details (path, duration, cover) SELECT ?1, ?2, ?3
         WHERE EXISTS (SELECT 1 FROM history WHERE path = ?1)
            OR EXISTS (SELECT 1 FROM items WHERE path = ?1)
            OR EXISTS (SELECT 1 FROM favorites WHERE path = ?1)
                ON CONFLICT(path) DO UPDATE SET
                    duration = COALESCE(excluded.duration, media_details.duration),
                    cover = COALESCE(media_details.cover, excluded.cover)",
        params![path.as_os_str().as_bytes(), duration, cover],
    )?;
    Ok(())
}

pub fn title(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn load_path(bytes: Vec<u8>) -> PathBuf {
    PathBuf::from(OsString::from_vec(bytes))
}

fn overlay_position(x: Option<f32>, y: Option<f32>) -> Option<OverlayPosition> {
    let (x, y) = (x?, y?);
    ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some(OverlayPosition { x, y })
}

fn overlay_zoom(zoom: i64) -> i8 {
    zoom.clamp(
        i64::from(OverlayPlacement::MIN_ZOOM),
        i64::from(OverlayPlacement::MAX_ZOOM),
    ) as i8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_library_commits_through_a_write_ahead_log() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("library.sqlite3");
        let db = Library::init(Connection::open(&path)?)?;
        let mode: String =
            db.0.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        let sync: i64 = db.0.query_row("PRAGMA synchronous", [], |row| row.get(0))?;
        assert_eq!((mode.as_str(), sync), ("wal", 1));
        // A second instance reads settings while this one is open.
        let reader = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Library::read_hardware_acceleration(&reader)?;
        Ok(())
    }

    #[test]
    fn sidebar_and_mouse_preferences_survive_reopening() -> Result<()> {
        let db = Library::temporary()?;
        assert_eq!(db.sidebar_view()?, SidebarView::default());
        assert_eq!(db.mouse_settings()?, MouseSettings::default());

        let playlist = db.create("Weekend")?;
        let view = SidebarView {
            open: true,
            tab: Tab::Playlist,
            playlist,
        };
        let mouse = MouseSettings {
            single: ClickAction::Nothing,
            double: ClickAction::Playback,
            wheel_seconds: 13,
        };
        db.save_sidebar_view(view)?;
        db.save_mouse_settings(mouse)?;
        let db = Library::init(db.0)?;
        assert_eq!(db.sidebar_view()?, view);
        assert_eq!(db.mouse_settings()?, mouse);

        db.save_sidebar_view(SidebarView {
            open: false,
            ..view
        })?;
        db.remove_playlist(playlist)?;
        assert_eq!(
            db.sidebar_view()?,
            SidebarView {
                open: false,
                playlist: DEFAULT_PLAYLIST,
                ..view
            }
        );
        assert_eq!(db.mouse_settings()?, mouse);
        Ok(())
    }

    #[test]
    fn saved_words_keep_distinct_contexts_after_reopening() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("library.sqlite3");
        let db = Library::init(Connection::open(&path)?)?;
        db.save_word("garden", "сад", "A quiet garden.")?;
        db.save_word("garden", "сад", "A quiet garden.")?;
        db.save_word("garden", "сад", "In the garden.")?;
        drop(db);
        let reopened = Library::init(Connection::open(path)?)?;
        assert_eq!(reopened.words()?.len(), 2);
        Ok(())
    }

    #[test]
    fn deleting_saved_word_removes_all_contexts_and_survives_reopening() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("library.sqlite3");
        let db = Library::init(Connection::open(&path)?)?;
        db.save_word("garden", "сад", "A quiet garden.")?;
        db.save_word("garden", "сад", "In the garden.")?;
        db.save_word("garden", "садовый", "A garden wall.")?;
        db.save_word("voice", "голос", "A quiet voice.")?;
        db.delete_word("garden")?;
        drop(db);
        let reopened = Library::init(Connection::open(path)?)?;
        assert_eq!(
            reopened.words()?,
            vec![("voice".into(), "голос".into(), "A quiet voice.".into())]
        );
        reopened.delete_word("garden")?;
        reopened.save_word("garden", "сад", "A quiet garden.")?;
        assert_eq!(reopened.words()?.len(), 2);
        Ok(())
    }

    #[test]
    fn playback_and_learning_settings_survive_reopening() -> Result<()> {
        let db = Library::temporary()?;
        assert_eq!(db.playback_settings()?, PlaybackSettings::default());
        let playback = PlaybackSettings {
            rate: 1.25,
            volume: 1.8,
            muted: true,
            voice: true,
            captions: true,
            condense: true,
            translation_enabled: false,
            dual: false,
            grammar: false,
            keep_study_controls: false,
            network_previews: true,
            follow: false,
            loop_video: true,
            show_ab: true,
            time: TimeDisplay {
                show_clock: true,
                show_remaining: true,
                clock_size: ClockSize::Large,
            },
        };
        let view = SidebarView {
            open: true,
            tab: Tab::Subtitles,
            playlist: DEFAULT_PLAYLIST,
        };
        let first = Path::new("first.mp4");
        let second = Path::new("second.mkv");
        let first_media = MediaSettings {
            frequency_colors: true,
            hide_frequency_legend: true,
            study: true,
            subtitles: SubtitleChoice::Sidecar(Some(load_path(b"/tmp/dialog-\xFF.ass".to_vec()))),
            original_subtitles: Some(OriginalSubtitles::Sidecar(load_path(
                b"/tmp/original-\xFE.srt".to_vec(),
            ))),
            video: Some(1),
            audio: Some(2),
            external_audio: Some(load_path(b"/tmp/dialog-\xFF.flac".to_vec())),
            a: Some(6.12),
            b: Some(9.84),
            clock: OverlayPlacement {
                position: Some(OverlayPosition { x: 0.30, y: 0.72 }),
                zoom: 3,
            },
            caption: OverlayPlacement {
                position: Some(OverlayPosition { x: 0.62, y: 0.22 }),
                zoom: -2,
            },
        };
        let second_media = MediaSettings {
            subtitles: SubtitleChoice::Embedded(4),
            original_subtitles: Some(OriginalSubtitles::Embedded(2)),
            ..Default::default()
        };
        db.save_sidebar_view(view)?;
        db.save_playback_settings(playback)?;
        db.save_media_settings(first, &first_media)?;
        db.save_media_settings(second, &second_media)?;
        db.save(first, 8.12, Some(24.0), false, None)?;
        let db = Library::init(db.0)?;
        assert_eq!(db.last_video()?, Some((first.to_owned(), 8.12)));
        assert_eq!(db.sidebar_view()?, view);
        assert_eq!(db.playback_settings()?, playback);
        assert_eq!(db.media_settings(first)?, first_media);
        assert_eq!(db.media_settings(second)?, second_media);
        assert_eq!(
            db.media_settings(Path::new("new.mp4"))?,
            MediaSettings::default()
        );
        Ok(())
    }

    #[test]
    fn hardware_acceleration_defaults_to_on_and_can_be_read_at_startup() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE ui_preferences (
                id INTEGER PRIMARY KEY, sidebar_open INTEGER, sidebar_tab INTEGER,
                selected_playlist INTEGER, single_click INTEGER, double_click INTEGER,
                wheel_seconds INTEGER
             );",
        )?;
        assert!(Library::read_hardware_acceleration(&db)?);

        let db = Library::init(db)?;
        assert!(db.hardware_acceleration()?);
        use rivplayer::engine::DecodeMode;
        assert_eq!(
            db.decoder()?,
            DecoderSettings {
                mode: DecodeMode::Auto,
                node: None,
                direct: true
            }
        );
        let settings = DecoderSettings {
            mode: DecodeMode::Eco,
            node: Some(129),
            direct: false,
        };
        db.save_decoder(settings)?;
        db.save_hardware_acceleration(false)?;
        let db = Library::init(db.0)?;
        assert!(!db.hardware_acceleration()?);
        assert_eq!(db.decoder()?, settings);
        db.save_hardware_acceleration(true)?;
        assert!(db.hardware_acceleration()?);
        Ok(())
    }

    #[test]
    fn existing_loop_off_hides_ab_controls_and_preserves_other_settings() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE playback_preferences (
                 id INTEGER PRIMARY KEY,
                 rate REAL, volume REAL, muted INTEGER, voice INTEGER, captions INTEGER, follow INTEGER,
                 loop_media INTEGER, show_ab INTEGER
             );
             INSERT INTO playback_preferences VALUES (1, 1.25, 1.5, 0, 1, 1, 0, 0, 1);",
        )?;
        let db = Library::init(db)?;
        assert_eq!(
            db.playback_settings()?,
            PlaybackSettings {
                rate: 1.25,
                volume: 1.5,
                voice: true,
                captions: true,
                follow: false,
                ..Default::default()
            }
        );
        Ok(())
    }

    #[test]
    fn existing_media_preferences_gain_an_optional_external_audio_path() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE media_preferences (
                 path BLOB PRIMARY KEY, subtitle_kind INTEGER NOT NULL,
                 subtitle_track INTEGER, subtitle_path BLOB, video_track INTEGER,
                 audio_track INTEGER, loop_a REAL, loop_b REAL
             );
             INSERT INTO media_preferences VALUES (CAST('movie.mp4' AS BLOB), 1, 4, NULL, 3, 2, 2, 4);",
        )?;
        let db = Library::init(db)?;
        let mut settings = db.media_settings(Path::new("movie.mp4"))?;
        assert_eq!(settings.subtitles, SubtitleChoice::Embedded(4));
        assert_eq!(settings.audio, Some(2));
        assert_eq!(settings.external_audio, None);
        settings.external_audio = Some(PathBuf::from("dialogue.flac"));
        db.save_media_settings(Path::new("movie.mp4"), &settings)?;
        settings.external_audio = None;
        db.save_media_settings(Path::new("movie.mp4"), &settings)?;
        assert_eq!(db.media_settings(Path::new("movie.mp4"))?, settings);
        Ok(())
    }

    #[test]
    fn adjacent_playlist_items_follow_the_current_order() -> Result<()> {
        let mut db = Library::temporary()?;
        let paths = ["a.mp4", "b.mp4", "c.mp4"].map(PathBuf::from);
        db.append(DEFAULT_PLAYLIST, &paths)?;
        let playlist = DEFAULT_PLAYLIST;
        let [first, middle, last] = db
            .entries(List::Playlist(playlist))?
            .try_into()
            .ok()
            .unwrap();
        assert_eq!(
            db.adjacent_playlist_item(playlist, middle.id, true)?,
            Some((paths[2].clone(), last.id))
        );
        assert_eq!(
            db.adjacent_playlist_item(playlist, middle.id, false)?,
            Some((paths[0].clone(), first.id))
        );
        assert!(
            db.adjacent_playlist_item(playlist, last.id, true)?
                .is_none()
        );
        db.reorder(List::Playlist(playlist), last.id, Some(first.id))?;
        assert_eq!(
            db.adjacent_playlist_item(playlist, first.id, false)?,
            Some((paths[2].clone(), last.id))
        );
        db.remove_item(first.id)?;
        assert!(
            db.adjacent_playlist_item(playlist, first.id, true)?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn startup_recognizes_a_locked_library_and_reopens_it() -> Result<()> {
        let uri = format!(
            "file:rvp-startup-{}?mode=memory&cache=shared",
            std::process::id()
        );
        let db = Library::init(Connection::open(&uri)?)?;
        let saved = PlaybackSettings {
            volume: 0.45,
            ..Default::default()
        };
        db.save_playback_settings(saved)?;
        let path = Path::new("resume.mp4");
        db.save(path, 8.0, Some(24.0), false, None)?;

        let mut other = Connection::open(&uri)?;
        let lock = other.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match Library::init(Connection::open(&uri)?) {
            Ok(_) => anyhow::bail!("Expected a busy or locked library"),
            Err(err) => assert!(Library::is_busy(&err), "{err:#}"),
        }
        lock.rollback()?;

        let reopened = Library::init(Connection::open(&uri)?)?;
        assert_eq!(reopened.playback_settings()?, saved);
        assert_eq!(reopened.last_video()?, Some((path.to_owned(), 8.0)));
        Ok(())
    }

    #[test]
    fn positions_completion_and_native_paths() -> Result<()> {
        let db = Library::temporary()?;
        let path = load_path(b"/tmp/video-\xFF.mp4".to_vec());
        db.save(&path, 12.75, Some(100.0), false, Some(b"cover"))?;
        assert_eq!(db.resume(&path)?, 12.75);
        db.save(&path, 100.0, None, true, None)?;
        assert_eq!(db.resume(&path)?, 0.0);
        let entry = db.entries(List::History)?.pop().unwrap();
        assert_eq!(entry.path, path);
        assert_eq!(entry.duration, Some(100.0));
        assert!(entry.has_cover);
        assert_eq!(db.cover(&entry.path)?.as_deref(), Some(&b"cover"[..]));
        db.remove_history(entry.id)?;
        assert!(db.entries(List::History)?.is_empty());
        Ok(())
    }

    #[test]
    fn playlists_keep_order_and_duplicate_paths() -> Result<()> {
        let mut db = Library::temporary()?;
        let playlist = db.create("Test")?;
        let paths = ["video-a", "video-b", "video-a"].map(PathBuf::from);
        let first = db.append(playlist, &paths)?.unwrap();
        let before = db.entries(List::Playlist(playlist))?[2].id;
        db.reorder(List::Playlist(playlist), first, Some(before))?;
        let items = db.entries(List::Playlist(playlist))?;
        assert_eq!(items[0].path, paths[1]);
        assert_eq!(items[1].id, first);
        assert_ne!(items[1].id, items[2].id);
        db.remove_playlist(playlist)?;
        assert!(db.entries(List::Playlist(playlist))?.is_empty());
        Ok(())
    }

    #[test]
    fn session_tracks_latest_successful_save_and_clears_with_history() -> Result<()> {
        let db = Library::temporary()?;
        let first = PathBuf::from("first.mp4");
        let second = PathBuf::from("second.mp4");
        db.save(&first, 1.0, None, false, None)?;
        db.save(&second, 2.0, None, false, None)?;
        db.save(&first, 23.45678, None, false, None)?;
        let db = Library::init(db.0)?;
        assert_eq!(db.last_video()?, Some((first.clone(), 23.45678)));
        db.save(&first, 96.0, None, true, None)?;
        assert_eq!(db.last_video()?, Some((first, 0.0)));
        db.clear_history()?;
        assert!(Library::init(db.0)?.last_video()?.is_none());
        Ok(())
    }

    #[test]
    fn default_playlist_survives_clear_and_reopening() -> Result<()> {
        let mut db = Library::temporary()?;
        let other = db.create("Weekend")?;
        let paths = ["a.mp4", "b.mp4", "c.mp4", "d.mp4"].map(PathBuf::from);
        let first = db.append(DEFAULT_PLAYLIST, &paths)?.unwrap();
        db.append(other, &paths[..1])?;
        db.reorder(List::Playlist(DEFAULT_PLAYLIST), first, None)?;
        db.remove_playlist(DEFAULT_PLAYLIST)?;
        db.rename(DEFAULT_PLAYLIST, "changed")?;
        let db = Library::init(db.0)?;
        let items = db.entries(List::Playlist(DEFAULT_PLAYLIST))?;
        let order: Vec<_> = items.iter().map(|item| &item.path).collect();
        assert_eq!(order, [&paths[1], &paths[2], &paths[3], &paths[0]]);
        db.clear_playlist(DEFAULT_PLAYLIST)?;
        assert!(db.entries(List::Playlist(DEFAULT_PLAYLIST))?.is_empty());
        assert_eq!(db.entries(List::Playlist(other))?.len(), 1);
        let lists = db.playlists()?;
        assert_eq!(lists[0].id, DEFAULT_PLAYLIST);
        assert_eq!(lists[0].name, "Default Playlist");
        Ok(())
    }

    #[test]
    fn favorites_keep_order_and_artwork_when_history_is_cleared() -> Result<()> {
        let mut db = Library::temporary()?;
        let a = Path::new("a.mp4");
        let b = Path::new("b.mp4");
        db.save(a, 1.0, Some(12.0), false, Some(b"cover"))?;
        db.set_favorite(a, true)?;
        db.set_favorite(b, true)?;
        db.set_favorite(a, true)?;
        let favorites = db.entries(List::Favorites)?;
        db.reorder(List::Favorites, favorites[1].id, Some(favorites[0].id))?;
        db.clear_history()?;
        let mut db = Library::init(db.0)?;
        let favorites = db.entries(List::Favorites)?;
        assert_eq!(favorites[0].path, b);
        assert_eq!(favorites[1].path, a);
        assert_eq!(favorites[1].duration, Some(12.0));
        assert_eq!(db.cover(a)?.as_deref(), Some(&b"cover"[..]));
        db.set_favorite(a, false)?;
        assert!(db.cover(a)?.is_none());
        Ok(())
    }

    #[test]
    fn manual_history_order_survives_playback_updates_and_reopening() -> Result<()> {
        let mut db = Library::temporary()?;
        for path in ["first", "second", "third"] {
            db.save(Path::new(path), 0.0, None, false, None)?;
        }
        let recent = db.entries(List::History)?;
        let last = recent[2].path.clone();
        db.reorder(List::History, recent[0].id, None)?;
        db.save(&last, 2.5, None, false, None)?;
        let db = Library::init(db.0)?;
        let history = db.entries(List::History)?;
        assert_eq!(
            [history[0].id, history[1].id, history[2].id],
            [recent[1].id, recent[2].id, recent[0].id]
        );
        assert_eq!(db.last_video()?, Some((last, 2.5)));
        Ok(())
    }
}
