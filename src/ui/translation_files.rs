use std::{collections::BTreeMap, fs, io, path::Path};

use anyhow::{Context, Result};

use super::{
    library::Library,
    subtitle_translation::{Engine, Language},
    translation_checkpoint::publish,
};

type Translations = BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>>;

fn read(path: &Path) -> Result<Translations> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("Reading {}", path.display()))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Translations::new()),
        Err(err) => Err(err).with_context(|| format!("Reading {}", path.display())),
    }
}

pub fn lookup(
    video: &Path,
    db: &Library,
    engine: Engine,
    target: Language,
    source: &str,
) -> Result<Option<String>> {
    let path = video.with_added_extension("translations.json");
    if let Some(text) = read(&path)?
        .get(engine.name())
        .and_then(|languages| languages.get(target.name()))
        .and_then(|phrases| phrases.get(source))
    {
        return Ok(Some(text.clone()));
    }
    // Old versions shared a cache without video IDs. Recover only exact matches on use.
    let legacy = db.legacy_translation(engine, target, source)?;
    if let Some(text) = &legacy {
        save(video, engine, target, source, text)?;
    }
    Ok(legacy)
}

pub fn save(
    video: &Path,
    engine: Engine,
    target: Language,
    source: &str,
    text: &str,
) -> Result<()> {
    let path = video.with_added_extension("translations.json");
    // Lock a stable inode across read/modify/rename, including simultaneous first writes.
    let parent = video
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let lock = fs::File::open(parent)?;
    lock.lock()?;
    let mut all = read(&path)?;
    all.entry(engine.name().into())
        .or_default()
        .entry(target.name().into())
        .or_default()
        .insert(source.into(), text.into());
    publish(&path, &serde_json::to_vec_pretty(&all)?)
        .with_context(|| format!("Saving {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_writes_survive_copying_the_file_to_a_new_library() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("movie.mp4");
        std::thread::scope(|scope| {
            let save_mozilla = scope.spawn(|| {
                save(
                    &video,
                    Engine::Mozilla,
                    Language::Russian,
                    "Hello",
                    "Привет",
                )
            });
            save(
                &video,
                Engine::HyMt,
                Language::Russian,
                "Hello",
                "Здравствуйте",
            )?;
            save_mozilla.join().unwrap()
        })?;
        let copy = dir.path().join("copy.mp4");
        fs::copy(
            video.with_added_extension("translations.json"),
            copy.with_added_extension("translations.json"),
        )?;
        let db = Library::temporary()?;
        assert_eq!(
            lookup(&copy, &db, Engine::Mozilla, Language::Russian, "Hello")?.as_deref(),
            Some("Привет")
        );
        assert_eq!(
            lookup(&copy, &db, Engine::HyMt, Language::Russian, "Hello")?.as_deref(),
            Some("Здравствуйте")
        );
        assert_eq!(
            db.legacy_translation(Engine::Mozilla, Language::Russian, "Hello")?,
            None
        );
        Ok(())
    }
}
