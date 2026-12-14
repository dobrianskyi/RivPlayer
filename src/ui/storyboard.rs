use super::preview::{decode, encode, thumbnail};
use anyhow::{Result, ensure};
use crossbeam_channel::{Receiver, unbounded};
use eframe::egui::{Context, TextureHandle, TextureOptions};
use rivplayer::{engine, source::LocalFile};
use std::{
    collections::hash_map::DefaultHasher,
    fs::{self, File},
    hash::{Hash, Hasher},
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

const FRAMES: usize = 256;
const MAX_IMAGE: usize = 2 + 176 * 100 * 3;
const CACHE_LIMIT: u64 = 256 << 20;
const MAX_RAW: usize = FRAMES * (12 + MAX_IMAGE);
type Frame = (f64, Vec<u8>);

pub struct Storyboard {
    track: u32,
    interval: f64,
    cancel: Arc<AtomicBool>,
    receiver: Receiver<Frame>,
    frames: Vec<Frame>,
    texture: Option<(usize, TextureHandle)>,
}

impl Storyboard {
    pub fn track(&self) -> u32 {
        self.track
    }

    pub fn start(
        file: PathBuf,
        track: u32,
        origin: f64,
        duration: f64,
        generate: bool,
        ctx: Context,
    ) -> Self {
        let interval = (duration / FRAMES as f64).max(5.0);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (tx, receiver) = unbounded();
        std::thread::spawn(move || {
            rivplayer::source::background_io();
            let cache = cache_path(&file, track, origin, duration);
            if let Some(path) = &cache {
                if let Ok(frames) = load(path) {
                    for frame in frames {
                        if tx.send(frame).is_err() {
                            return;
                        }
                    }
                    let _ = File::options()
                        .write(true)
                        .open(path)
                        .and_then(|f| f.set_modified(SystemTime::now()));
                    ctx.request_repaint();
                    return;
                }
            }
            if !generate || stop.load(Ordering::Relaxed) {
                return;
            }
            let mut raw = Vec::new();
            let mut count = 0;
            let result = engine::scan_previews(
                &LocalFile(file),
                track,
                origin,
                interval,
                &stop,
                |time, picture| {
                    if count >= FRAMES {
                        return;
                    }
                    if let Some(image) = thumbnail(picture) {
                        let data = encode(&image);
                        raw.extend(time.to_le_bytes());
                        raw.extend((data.len() as u32).to_le_bytes());
                        raw.extend(&data);
                        count += 1;
                        let _ = tx.send((time, data));
                        ctx.request_repaint();
                    }
                },
            );
            if result.is_ok()
                && count > 0
                && !stop.load(Ordering::Relaxed)
                && let Some(path) = cache
            {
                let _ = save(&path, &raw);
            }
        });
        Self {
            track,
            interval,
            cancel,
            receiver,
            frames: Vec::new(),
            texture: None,
        }
    }

    /// DMA-BUF frames deliberately have no CPU planes. Reuse an already
    /// decoded preview instead of downloading a full frame just for history.
    pub fn cover(&mut self) -> Option<Vec<u8>> {
        self.frames.extend(self.receiver.try_iter());
        self.frames.iter().take(12).find_map(|(_, data)| {
            decode(data)
                .filter(super::preview::has_detail)
                .map(|_| data.clone())
        })
    }

    pub fn image(&mut self, ctx: &Context, time: f64) -> Option<TextureHandle> {
        self.frames.extend(self.receiver.try_iter());
        let (index, (at, data)) = self
            .frames
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| (a.0 - time).abs().total_cmp(&(b.0 - time).abs()))?;
        if (at - time).abs() > self.interval * 1.5 {
            return None;
        }
        if let Some((i, texture)) = &self.texture
            && *i == index
        {
            return Some(texture.clone());
        }
        let texture = ctx.load_texture("seek-storyboard", decode(data)?, TextureOptions::LINEAR);
        self.texture = Some((index, texture.clone()));
        Some(texture)
    }
}

impl Drop for Storyboard {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn clean_on_startup() {
    std::thread::spawn(|| {
        if let Some(dir) = cache_directory() {
            prune(&dir);
        }
    });
}

fn cache_directory() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?;
    Some(root.join("rivplayer/previews/v1"))
}

pub use rivplayer::source::is_network_file;
use rivplayer::source::kio_smb_path;

fn cache_path(file: &Path, track: u32, origin: f64, duration: f64) -> Option<PathBuf> {
    let meta = file.metadata().ok()?;
    let mut h = DefaultHasher::new();
    if let Some(remote) = kio_smb_path(file) {
        "smb".hash(&mut h);
        remote.hash(&mut h);
    } else {
        file.hash(&mut h);
        meta.dev().hash(&mut h);
        meta.ino().hash(&mut h);
    }
    (
        meta.len(),
        meta.modified().ok()?,
        track,
        origin.to_bits(),
        duration.to_bits(),
    )
        .hash(&mut h);
    Some(cache_directory()?.join(format!("{:016x}.board", h.finish())))
}

fn save(path: &Path, raw: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&miniz_oxide::deflate::compress_to_vec_zlib(raw, 1))?;
    tmp.persist(path)?;
    prune(dir);
    Ok(())
}

fn load(path: &Path) -> Result<Vec<Frame>> {
    ensure!(path.metadata()?.len() <= (MAX_RAW + 65536) as u64);
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&fs::read(path)?, MAX_RAW)
        .map_err(|_| anyhow::anyhow!("Invalid preview cache"))?;
    let mut data = raw.as_slice();
    let mut frames = Vec::new();
    while !data.is_empty() {
        ensure!(frames.len() < FRAMES && data.len() >= 12);
        let time = f64::from_le_bytes(data[..8].try_into()?);
        let len = u32::from_le_bytes(data[8..12].try_into()?) as usize;
        ensure!(time.is_finite() && len <= MAX_IMAGE && len >= 2 && data.len() >= 12 + len);
        let image = &data[12..12 + len];
        ensure!(
            image[0] > 0
                && image[1] > 0
                && 2 + usize::from(image[0]) * usize::from(image[1]) * 3 == len
        );
        frames.push((time, image.to_vec()));
        data = &data[12 + len..];
    }
    ensure!(!frames.is_empty());
    Ok(frames)
}

fn prune(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().is_some_and(|s| s == "board")
            && let Ok(meta) = e.metadata()
            && let Ok(time) = meta.modified()
        {
            files.push((time, meta.len(), path));
        }
    }
    files.sort_unstable();
    let mut size: u64 = files.iter().map(|(_, len, _)| len).sum();
    for (time, len, path) in files {
        if size <= CACHE_LIMIT
            && time.elapsed().unwrap_or_default() < Duration::from_secs(30 * 86400)
        {
            break;
        }
        if fs::remove_file(path).is_ok() {
            size -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_roundtrip_and_cleanup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("current.board");
        let mut data = 3.5f64.to_le_bytes().to_vec();
        data.extend(5u32.to_le_bytes());
        data.extend([1, 1, 10, 20, 30]);
        let stale = dir.path().join("old.board");
        File::create(&stale)?.set_modified(SystemTime::UNIX_EPOCH)?;
        let unrelated = dir.path().join("keep.txt");
        File::create(&unrelated)?.set_modified(SystemTime::UNIX_EPOCH)?;
        save(&path, &data)?;
        assert_eq!(load(&path)?, vec![(3.5, vec![1, 1, 10, 20, 30])]);
        assert!(!stale.exists() && unrelated.exists());
        fs::write(&path, b"truncated")?;
        assert!(load(&path).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires RIVPLAYER_PREVIEW_VIDEO pointing to a local video"]
    fn scan_and_reopen_local_video() -> Result<()> {
        let file = PathBuf::from(std::env::var_os("RIVPLAYER_PREVIEW_VIDEO").unwrap());
        let mut info = None;
        engine::run(
            &LocalFile(file.clone()),
            Default::default(),
            &AtomicBool::new(false),
            |e| {
                if let engine::Event::Info(i) = e {
                    info = Some(i);
                    return false;
                }
                true
            },
        )?;
        let info = info.unwrap();
        let track = info.current_video.unwrap();
        let duration = info.duration.unwrap();
        let path = cache_path(&file, track, info.start, duration).unwrap();
        for attempt in 1..=2 {
            let start = std::time::Instant::now();
            let board = Storyboard::start(
                file.clone(),
                track,
                info.start,
                duration,
                true,
                Context::default(),
            );
            let first = board.receiver.recv_timeout(Duration::from_secs(30))?;
            let latency = start.elapsed();
            let mut frames = vec![first];
            frames.extend(board.receiver.iter());
            ensure!(frames.last().unwrap().0 >= duration * 0.9);
            ensure!(load(&path)? == frames);
            println!(
                "Open {attempt}: {} frames, first {:.2?}, complete {:.2?}, {} bytes",
                frames.len(),
                latency,
                start.elapsed(),
                path.metadata()?.len()
            );
        }
        Ok(())
    }
}
