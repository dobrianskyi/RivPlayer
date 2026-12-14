//! The manifest identifies the exact input. The SRT contains only committed cues.
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

use super::subtitle_translation::Engine;
use anyhow::{Context, Result, ensure};
use rivplayer::engine::{Cue, read_sidecar, srt_block};
use tempfile::NamedTempFile;

pub struct Checkpoint {
    engine: Engine,
    directory: PathBuf,
    manifest: PathBuf,
    partial: PathBuf,
    file: File,
    len: u64,
    // Serialize selection, resumption and final publication across player instances.
    _lock: File,
}

pub(super) fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

impl Checkpoint {
    pub fn open(video: &Path, cues: &[Cue], engine: Engine) -> Result<(Self, Vec<Cue>)> {
        let lock = File::open(video)?;
        lock.try_lock()
            .context("Another instance is translating this video")?;
        let directory = video.with_added_extension(match engine {
            Engine::HyMt => "translation-work",
            Engine::Mozilla => "mozilla.translation-work",
        });
        fs::create_dir_all(&directory)?;
        File::open(
            directory
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
        .sync_all()?;
        let source = serde_json::to_vec(
            &cues
                .iter()
                .map(|c| (c.start.to_bits(), c.end.to_bits(), &c.text))
                .collect::<Vec<_>>(),
        )?;
        for slot in 1.. {
            let manifest = directory.join(format!("{slot}.source.json"));
            let partial = directory.join(format!("{slot}.partial.srt"));
            if manifest.try_exists()? {
                if fs::read(&manifest)? != source {
                    continue;
                }
            } else {
                if partial.try_exists()? {
                    continue;
                }
                publish(&manifest, &source)?;
            }
            let mut completed = Vec::new();
            let mut len = 0;
            if partial.try_exists()? {
                // A torn final block can parse as a valid but truncated subtitle.
                let bytes = fs::read(&partial)?;
                len = bytes
                    .windows(2)
                    .rposition(|w| w == b"\n\n")
                    .map_or(0, |i| i + 2) as u64;
                if len != bytes.len() as u64 {
                    File::options().write(true).open(&partial)?.set_len(len)?;
                }
                if len > 0 {
                    completed = read_sidecar(&partial)?;
                }
                ensure!(
                    completed.len() <= cues.len(),
                    "Invalid translation checkpoint"
                );
                for (idx, (saved, original)) in completed.iter_mut().zip(cues).enumerate() {
                    ensure!(
                        (saved.start - original.start.max(0.)).abs() <= 0.0011
                            && (saved.end - original.end.max(0.)).abs() <= 0.0016,
                        "Invalid saved timing for subtitle {}",
                        idx + 1
                    );
                    saved.start = original.start;
                    saved.end = original.end;
                }
            }
            let file = File::options().create(true).append(true).open(&partial)?;
            File::open(&directory)?.sync_all()?;
            return Ok((
                Self {
                    engine,
                    directory,
                    manifest,
                    partial,
                    file,
                    len,
                    _lock: lock,
                },
                completed,
            ));
        }
        unreachable!()
    }

    pub fn append(&mut self, index: usize, cue: &Cue) -> Result<()> {
        let block = srt_block(index, cue.start, cue.end, &cue.text);
        let len = self.len + block.len() as u64;
        ensure!(
            len <= 8 * 1024 * 1024,
            "Translation exceeds the 8 MiB subtitle limit"
        );
        let result = self
            .file
            .write_all(block.as_bytes())
            .and_then(|_| self.file.flush())
            .and_then(|_| {
                if (index + 1).is_multiple_of(32) {
                    self.sync()
                } else {
                    Ok(())
                }
            });
        if let Err(error) = result {
            self.file.set_len(self.len)?;
            return Err(error.into());
        }
        self.len = len;
        Ok(())
    }
    pub fn sync(&self) -> std::io::Result<()> {
        self.file.sync_all()
    }

    pub fn finish(&self, video: &Path) -> Result<PathBuf> {
        self.sync()?;
        // Link the already synced SRT without overwriting any previous export.
        for revision in 1.. {
            let suffix = if revision == 1 {
                format!("{}.srt", self.engine.suffix())
            } else {
                format!("{}-{revision}.srt", self.engine.suffix())
            };
            let output = video.with_extension(suffix);
            match fs::hard_link(&self.partial, &output) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                // Removable media may not support hard links.
                Err(_) => {
                    let parent = self.directory.parent().unwrap();
                    let mut temp = NamedTempFile::new_in(parent)?;
                    std::io::copy(&mut File::open(&self.partial)?, &mut temp)?;
                    temp.as_file().sync_all()?;
                    match temp.persist_noclobber(&output) {
                        Ok(_) => {}
                        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            let parent = self
                .directory
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            File::open(parent)?.sync_all()?;
            // Best effort after publication. Never remove a different track's progress.
            if fs::remove_file(&self.partial).is_ok() {
                let _ = fs::remove_file(&self.manifest);
                let _ = fs::remove_dir(&self.directory);
            }
            return Ok(output);
        }
        unreachable!()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_recovers_only_committed_cues_for_the_same_source() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let video = tmp.path().join("movie.mp4");
        File::create(&video)?;
        let cues = [
            Cue {
                start: 1.0004,
                end: 2.5,
                text: "One.".into(),
            },
            Cue {
                start: 2.5,
                end: 4.,
                text: "Two.".into(),
            },
        ];
        let mut translated = cues[0].clone();
        translated.text.push_str("\nОдин.");
        let (mut checkpoint, restored) = Checkpoint::open(&video, &cues, Engine::HyMt)?;
        assert!(restored.is_empty());
        checkpoint.append(0, &translated)?;
        assert!(Checkpoint::open(&video, &cues, Engine::HyMt).is_err());
        File::options()
            .append(true)
            .open(&checkpoint.partial)?
            .write_all(b"2\n00:00:02,500 --> 00:00:04,000\nTw")?;
        drop(checkpoint);
        let mut changed = cues.clone();
        changed[1].text = "Three.".into();
        let (other, restored) = Checkpoint::open(&video, &changed, Engine::HyMt)?;
        assert!(restored.is_empty());
        drop(other);
        let (mut resumed, restored) = Checkpoint::open(&video, &cues, Engine::HyMt)?;
        assert_eq!(restored, vec![translated]);
        let second = Cue {
            text: "Two.\nДва.".into(),
            ..cues[1].clone()
        };
        resumed.append(1, &second)?;
        let prior = video.with_extension("hy-mt.en-ru.srt");
        fs::write(&prior, "Keep me")?;
        let result = resumed.finish(&video)?;
        assert_eq!(fs::read_to_string(prior)?, "Keep me");
        assert_eq!(read_sidecar(&result)?[1], second);
        Ok(())
    }
}
