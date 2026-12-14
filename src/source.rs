mod fragmented;
mod network;
mod playback;
pub use network::{background_io, is_network_file, kio_smb_path};
pub(crate) use playback::CachedSource;
pub use playback::PlaybackInput;
mod mpeg1ps;

use std::{
    fs::File,
    io::{BufReader, SeekFrom},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use oxideav_core::{CodecInfo, CodecTag, Demuxer, ReadSeek, RuntimeContext};

/// A provider supplies media without depending on the UI or decoders.
/// Segmented providers can expose cached byte ranges or merge their own
/// parallel audio and video streams through a demuxer.
pub trait MediaSource: Send + Sync {
    fn title(&self) -> String;
    fn extension(&self) -> Option<&str>;
    fn reader(&self) -> Result<Box<dyn ReadSeek>>;
    fn open_demuxer(&self, ctx: &RuntimeContext) -> Result<Box<dyn Demuxer>> {
        open(ctx, self).map(|(demux, _)| demux)
    }

    fn open_described(&self, ctx: &RuntimeContext) -> Result<(Box<dyn Demuxer>, String)> {
        let demux = self.open_demuxer(ctx)?;
        let format = demux.format_name().to_owned();
        Ok((demux, format))
    }

    fn playback_input(&self, ctx: &RuntimeContext, _seek: bool) -> Result<PlaybackInput> {
        let (demux, label) = self.open_described(ctx)?;
        Ok(PlaybackInput::new(demux, label))
    }

    fn sidecar(&self) -> Option<PathBuf> {
        None
    }

    fn remote(&self) -> bool {
        false
    }
    fn byte_len(&self) -> Option<u64> {
        None
    }
}

pub struct LocalFile(pub PathBuf);

impl LocalFile {
    pub fn optimized_sidecar(&self) -> Option<PathBuf> {
        let prefix = self.0.with_extension("optimized");
        let prefix = prefix.file_name()?.as_encoded_bytes();
        self.caption_files()
            .filter_map(|path| {
                let suffix = path.file_stem()?.as_encoded_bytes().strip_prefix(prefix)?;
                let revision = if suffix.is_empty() {
                    1
                } else {
                    let digits = suffix.strip_prefix(b"-")?;
                    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
                        return None;
                    }
                    std::str::from_utf8(digits).ok()?.parse::<u64>().ok()?
                };
                Some((revision, path))
            })
            .max()
            .map(|(_, path)| path)
    }

    fn caption_files(&self) -> impl Iterator<Item = PathBuf> + '_ {
        let directory = self
            .0
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::read_dir(directory)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| is_caption(path) && path.is_file())
    }
}

impl MediaSource for LocalFile {
    fn remote(&self) -> bool {
        is_network_file(&self.0)
    }
    fn playback_input(&self, ctx: &RuntimeContext, _seek: bool) -> Result<PlaybackInput> {
        open_input(ctx, self)
    }
    fn open_described(&self, ctx: &RuntimeContext) -> Result<(Box<dyn Demuxer>, String)> {
        open(ctx, self)
    }

    fn title(&self) -> String {
        self.0
            .file_name()
            .unwrap_or(self.0.as_os_str())
            .to_string_lossy()
            .into_owned()
    }

    fn extension(&self) -> Option<&str> {
        self.0.extension()?.to_str()
    }

    fn reader(&self) -> Result<Box<dyn ReadSeek>> {
        let file = File::open(&self.0).with_context(|| format!("Opening {}", self.0.display()))?;
        if self.remote() && file.metadata()?.is_file() {
            return Ok(Box::new(network::Remote::new(file)?));
        }
        Ok(Box::new(BufReader::with_capacity(64 * 1024, file)))
    }

    fn sidecar(&self) -> Option<PathBuf> {
        self.optimized_sidecar()
            .or_else(|| {
                ["srt", "vtt", "ass", "ssa", "sup", "idx"]
                    .into_iter()
                    .map(|ext| self.0.with_extension(ext))
                    .find(|p| p.is_file())
            })
            .or_else(|| {
                let stem = self.0.file_stem()?.as_encoded_bytes();
                self.caption_files()
                    .filter(|path| {
                        path.file_name()
                            .and_then(|name| name.as_encoded_bytes().strip_prefix(stem))
                            .is_some_and(|suffix| suffix.starts_with(b"."))
                    })
                    .min()
            })
    }

    fn byte_len(&self) -> Option<u64> {
        let metadata = self.0.metadata().ok()?;
        metadata.is_file().then_some(metadata.len())
    }
}

pub fn runtime() -> RuntimeContext {
    let mut ctx = RuntimeContext::new();
    oxideav_ac3::register(&mut ctx);
    oxideav_avi::register(&mut ctx);
    oxideav_flv::register(&mut ctx);
    oxideav_mpegts::register(&mut ctx);
    oxideav_ogg::register(&mut ctx);
    oxideav_mpeg12video::register(&mut ctx);
    oxideav_theora::register(&mut ctx);
    oxideav_mpeg4video::register(&mut ctx);
    ctx.containers.register_extension("3gp", "mp4");
    ctx.containers.register_extension("m4v", "mp4");
    oxideav_mkv::register_containers(&mut ctx.containers);
    oxideav_mov::registry::register(&mut ctx);
    oxideav_mp4::register_containers(&mut ctx.containers);
    oxideav_flac::register_containers(&mut ctx.containers);
    oxideav_mp3::register(&mut ctx);
    oxideav_h264::register_codecs(&mut ctx.codecs);
    oxideav_h265::register(&mut ctx);
    oxideav_vp8::register(&mut ctx);
    oxideav_vp9::register(&mut ctx);
    for (id, tags) in [
        ("av1", &[*b"av01"][..]),
        ("aac", &[*b"mp4a"][..]),
        ("opus", &[*b"Opus"][..]),
        ("flac", &[*b"fLaC"][..]),
    ] {
        ctx.codecs
            .register(CodecInfo::new(id.into()).tags(tags.iter().map(CodecTag::fourcc)));
    }
    ctx
}

fn open(
    ctx: &RuntimeContext,
    source: &(impl MediaSource + ?Sized),
) -> Result<(Box<dyn Demuxer>, String)> {
    Ok(open_input(ctx, source)?.into_parts())
}

fn open_input(ctx: &RuntimeContext, source: &(impl MediaSource + ?Sized)) -> Result<PlaybackInput> {
    let mut reader = source.reader()?;
    let mut header = [0; 5];
    let mpeg1 = reader.read_exact(&mut header).is_ok()
        && header[..4] == [0, 0, 1, 0xba]
        && header[4] & 0xf0 == 0x20;
    reader.seek(SeekFrom::Start(0))?;
    if mpeg1 {
        return Ok(PlaybackInput::new(
            Box::new(mpeg1ps::open(reader)?),
            "mpeg1ps".into(),
        ));
    }
    let format = ctx
        .containers
        .probe_input(reader.as_mut(), source.extension())?;
    if format == "mov"
        && let Ok(mov) = ctx
            .containers
            .open_demuxer("mov", source.reader()?, &ctx.codecs)
    {
        return Ok(PlaybackInput::new(mov, "mov".into()));
    }
    if matches!(format.as_str(), "matroska" | "webm") {
        let mkv = oxideav_mkv::demux::open_typed(reader, &ctx.codecs)?;
        return Ok(PlaybackInput::matroska(mkv));
    }
    if format == "mp4" || format == "mov" {
        let mp4 = oxideav_mp4::demux::open_typed(reader, &ctx.codecs)?;
        let label = match mp4.major_brand().as_ref() {
            Some(b"qt  ") => "mov",
            Some(b"M4V " | b"M4VH" | b"M4VP") => "m4v",
            Some(brand) if brand.starts_with(b"3gp") || brand.starts_with(b"3g2") => "3gp",
            _ => "mp4",
        }
        .to_owned();
        if mp4.is_fragmented()
            && let Some(fragmented) = fragmented::Fragmented::open(&mp4, source.reader()?)?
        {
            return Ok(PlaybackInput::new(Box::new(fragmented), label));
        }
        return Ok(PlaybackInput::new(Box::new(mp4), label));
    }
    Ok(PlaybackInput::new(
        ctx.containers.open_demuxer(&format, reader, &ctx.codecs)?,
        format,
    ))
}

pub fn is_caption(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["srt", "vtt", "ass", "ssa", "sup", "idx"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
}
