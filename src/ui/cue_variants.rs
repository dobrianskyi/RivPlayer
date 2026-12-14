use std::{collections::HashMap, path::Path};

use super::{
    library::Library,
    subtitle_translation::{Engine, Language, Surface, Translator},
};
use anyhow::Result;
use eframe::egui;

#[derive(Clone, Hash, PartialEq, Eq)]
pub struct CueKey {
    pub start: u64,
    pub english: String,
}

pub struct Toggle {
    pub key: CueKey,
    pub baseline: Option<Engine>,
    pub has_russian: bool,
}

// Look up an exported alternative even when it came from another library database.
#[derive(Default)]
pub(super) struct TrackCache(
    HashMap<std::path::PathBuf, (std::time::SystemTime, Vec<rivplayer::engine::Cue>)>,
);
impl TrackCache {
    pub(super) fn exported_translation(
        &mut self,
        base: &Path,
        engine: Engine,
        cue: &CueKey,
    ) -> Option<String> {
        let source_engine = Engine::from_path(base)?;
        let name = base.file_stem()?.to_str()?;
        let lower = name.to_ascii_lowercase();
        let prefix = &name[..lower.rfind(source_engine.suffix())?];
        let parent = base.parent()?;
        let mut candidates: Vec<_> = std::fs::read_dir(parent)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let filename = path.file_stem()?.to_str()?.to_ascii_lowercase();
                let suffix = filename.strip_prefix(&format!(
                    "{}{}",
                    prefix.to_ascii_lowercase(),
                    engine.suffix()
                ))?;
                let revision = if suffix.is_empty() {
                    1
                } else {
                    suffix.strip_prefix('-')?.parse::<u32>().ok()?
                };
                (path.extension()?.eq_ignore_ascii_case("srt")).then_some((revision, path))
            })
            .collect();
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        let time = f64::from_bits(cue.start);
        for (_, path) in candidates {
            let Ok(stamp) = path.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            if self.0.get(&path).is_none_or(|(t, _)| *t != stamp) {
                let Ok(cues) = rivplayer::engine::read_sidecar(&path) else {
                    continue;
                };
                if self.0.len() >= 4 {
                    self.0.clear();
                }
                self.0.insert(path.clone(), (stamp, cues));
            }
            let cues = &self.0[&path].1;
            for line in cues.iter().filter(|c| (c.start - time).abs() <= 0.001) {
                let (en, ru) = super::study::lines(&line.text);
                if en == cue.english && !ru.is_empty() {
                    return Some(ru);
                }
            }
        }
        None
    }
}

#[derive(Default)]
pub struct Variants {
    selected: HashMap<CueKey, (Engine, String)>,
    pending: Option<(CueKey, Engine)>,
    translator: Translator,
}

impl Variants {
    pub fn retain_current_cue(&mut self, current: Option<&CueKey>) {
        self.selected.retain(|key, _| Some(key) == current);
        if self
            .pending
            .as_ref()
            .is_some_and(|(key, _)| Some(key) != current)
        {
            self.pending = None;
            self.translator.clear();
        }
    }

    pub fn track_finished(&mut self, baseline: Engine) {
        self.selected.retain(|_, (engine, _)| *engine != baseline);
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, engine)| *engine == baseline)
        {
            self.pending = None;
            self.translator.clear();
        }
    }

    pub fn selected(&self, key: &CueKey) -> Option<&str> {
        if let Some((pending, engine)) = &self.pending
            && pending == key
        {
            return Some(match engine {
                Engine::Mozilla => "Идёт перевод Mozilla…",
                Engine::HyMt => "Перевод Hy-MT…",
            });
        }
        self.selected.get(key).map(|(_, text)| text.as_str())
    }

    pub fn button(&self, cue: &Toggle) -> (&'static str, Option<Engine>) {
        if let Some((key, engine)) = &self.pending
            && key == &cue.key
        {
            return (
                match engine {
                    Engine::Mozilla => "Mozilla…",
                    Engine::HyMt => "Hy-MT…",
                },
                Some(*engine),
            );
        }
        let engine = self
            .selected
            .get(&cue.key)
            .map(|(e, _)| *e)
            .or(cue.baseline.filter(|_| cue.has_russian));
        (
            engine.map_or(
                if cue.has_russian { "SRT" } else { "Translate" },
                Engine::name,
            ),
            engine,
        )
    }

    pub fn can_switch(&self, cue: &Toggle) -> bool {
        if self.selected(&cue.key).is_some() {
            return true;
        }
        super::components::LOCAL.translates(self.next_engine(cue))
    }

    fn next_engine(&self, cue: &Toggle) -> Engine {
        let current = self
            .selected
            .get(&cue.key)
            .map(|(engine, _)| *engine)
            .or(cue.baseline.filter(|_| cue.has_russian));
        current.map_or(
            if cue.has_russian {
                Engine::HyMt
            } else {
                super::components::LOCAL
                    .engine(Language::Russian)
                    .unwrap_or(Engine::Mozilla)
            },
            Engine::other,
        )
    }

    pub fn toggle(
        &mut self,
        ctx: &egui::Context,
        video: &Path,
        db: &Library,
        cue: Toggle,
        sidecar: Option<&Path>,
    ) -> Result<()> {
        let cancelled = self.pending.take().is_some_and(|(key, _)| key == cue.key);
        self.translator.clear();
        if cancelled {
            return Ok(());
        }
        if cue.has_russian && self.selected.remove(&cue.key).is_some() {
            return Ok(());
        }
        let next = self.next_engine(&cue);
        self.translator.start(
            ctx,
            video,
            db,
            Surface::Video,
            super::subtitle_translation::Prompt {
                source: cue.key.english.clone(),
                engine: next,
                target: Language::Russian,
            },
            sidecar.map(|p| (p.into(), cue.key.clone())),
        );
        self.pending = Some((cue.key, next));
        Ok(())
    }

    pub fn poll(&mut self, ctx: &egui::Context) -> Result<()> {
        self.translator.poll(ctx);
        let Some(result) = self
            .translator
            .view(Surface::Video)
            .and_then(|v| v.result.clone())
        else {
            return Ok(());
        };
        self.translator.clear();
        let Some((key, engine)) = self.pending.take() else {
            return Ok(());
        };
        let text = result
            .map_err(anyhow::Error::msg)?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() {
            // Neither a saved alternative nor an installed engine.
            self.selected.remove(&key);
        } else {
            self.selected.insert(key, (engine, text));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(variants: &mut Variants, ctx: &egui::Context) -> Result<()> {
        let start = std::time::Instant::now();
        while variants.pending.is_some() {
            assert!(start.elapsed().as_secs() < 5);
            variants.poll(ctx)?;
            std::thread::yield_now();
        }
        Ok(())
    }
    fn cue(start: f64) -> Toggle {
        Toggle {
            key: CueKey {
                start: start.to_bits(),
                english: "One.".into(),
            },
            baseline: Some(Engine::Mozilla),
            has_russian: true,
        }
    }

    #[test]
    fn revisiting_a_cue_requires_an_explicit_switch_even_with_a_cached_translation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("movie.mp4");
        let db = Library::temporary()?;
        let ctx = egui::Context::default();
        super::super::translation_files::save(
            &video,
            Engine::HyMt,
            Language::Russian,
            "One.",
            "Один.",
        )?;
        let mut variants = Variants::default();
        for next in [Some(cue(5.).key), None] {
            variants.toggle(&ctx, &video, &db, cue(1.), None)?;
            wait(&mut variants, &ctx)?;
            variants.retain_current_cue(Some(&cue(1.).key));
            assert_eq!(variants.selected(&cue(1.).key), Some("Один."));
            variants.retain_current_cue(next.as_ref());
            variants.retain_current_cue(Some(&cue(1.).key));
            assert_eq!(variants.selected(&cue(1.).key), None);
            assert_eq!(variants.button(&cue(1.)).0, "Mozilla");
        }
        variants.pending = Some((cue(1.).key, Engine::HyMt));
        variants.retain_current_cue(Some(&cue(5.).key));
        assert!(variants.pending.is_none());
        Ok(())
    }

    #[test]
    fn pending_translation_replaces_only_its_cue_until_cancelled() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("movie.mp4");
        let db = Library::temporary()?;
        let mut variants = Variants {
            pending: Some((cue(1.).key, Engine::HyMt)),
            ..Default::default()
        };
        assert_eq!(variants.selected(&cue(1.).key), Some("Перевод Hy-MT…"));
        assert!(variants.selected(&cue(5.).key).is_none());
        variants.toggle(&egui::Context::default(), &video, &db, cue(1.), None)?;
        assert!(variants.selected(&cue(1.).key).is_none());
        assert_eq!(variants.button(&cue(1.)).0, "Mozilla");
        Ok(())
    }

    #[test]
    fn a_full_alternative_is_loaded_once_and_toggles_only_this_cue() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("movie.mozilla.en-ru.srt");
        let alt = temp.path().join("movie.hy-mt.en-ru-2.srt");
        std::fs::write(&alt, "1\n00:00:01,000 --> 00:00:02,000\nOne.\nОдин.\n")?;
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("movie.mp4");
        let db = Library::temporary()?;
        let mut variants = Variants::default();
        let ctx = egui::Context::default();
        variants.toggle(&ctx, &video, &db, cue(1.), Some(&base))?;
        wait(&mut variants, &ctx)?;
        assert_eq!(variants.button(&cue(1.)).0, "Hy-MT");
        assert_eq!(variants.selected(&cue(1.).key), Some("Один."));
        assert_eq!(variants.selected(&cue(5.).key), None);
        variants.toggle(&ctx, &video, &db, cue(1.), Some(&base))?;
        wait(&mut variants, &ctx)?;
        assert_eq!(variants.button(&cue(1.)).0, "Mozilla");
        assert_eq!(variants.selected(&cue(1.).key), None);
        variants.toggle(&ctx, &video, &db, cue(1.), None)?;
        wait(&mut variants, &ctx)?;
        assert_eq!(variants.selected(&cue(1.).key), Some("Один."));
        assert!(variants.pending.is_none());
        Ok(())
    }
}
