// Optional packs live alongside the running executable in both installation layouts.
use std::{path::Path, sync::LazyLock};

use super::{
    subtitle_generation::Model,
    subtitle_translation::{Engine, Language},
};

pub static LOCAL: LazyLock<Components> = LazyLock::new(|| {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Components::detect))
        .unwrap_or_default()
});

#[derive(Default)]
pub struct Components {
    mozilla: bool,
    hy_mt: bool,
    speech: [bool; 3],
}

impl Components {
    fn detect(dir: &Path) -> Self {
        let moz = dir.join("mozilla");
        let mozilla = ["node", "server.cjs"]
            .into_iter()
            .chain(
                include_str!("../../assets/mozilla/downloads.txt")
                    .lines()
                    .filter_map(|line| line.split_whitespace().next())
                    .filter(|name| !name.ends_with(".txt")),
            )
            .all(|name| moz.join(name).is_file());
        Self {
            mozilla,
            hy_mt: dir.join(super::subtitle_translation::MODEL).is_file()
                && dir.join("translator/llama-server").is_file(),
            speech: [Model::GigaAm, Model::ParakeetEnglish, Model::ParakeetUltra]
                .map(|model| dir.join("wavo").is_file() && dir.join(model.file()).is_file()),
        }
    }
    pub fn translates(&self, engine: Engine) -> bool {
        match engine {
            Engine::Mozilla => self.mozilla,
            Engine::HyMt => self.hy_mt,
        }
    }
    pub fn engine(&self, target: Language) -> Option<Engine> {
        if self.mozilla && target != Language::German {
            Some(Engine::Mozilla)
        } else {
            self.hy_mt.then_some(Engine::HyMt)
        }
    }
    pub fn generates(&self, model: Model) -> bool {
        self.speech[model as usize]
    }
    pub fn any_speech(&self) -> bool {
        self.speech.contains(&true)
    }
}

#[test]
fn missing_packs_only_disable_their_own_features() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let empty = Components::detect(dir);
    assert!(!empty.any_speech() && empty.engine(Language::Russian).is_none());
    for name in ["wavo", Model::ParakeetEnglish.file()] {
        std::fs::write(dir.join(name), []).unwrap();
    }
    let speech = Components::detect(dir);
    assert!(speech.generates(Model::ParakeetEnglish));
    assert!(!speech.generates(Model::GigaAm) && !speech.generates(Model::ParakeetUltra));
    assert!(speech.engine(Language::English).is_none());
}
