use super::*;
use oxideav_core::{Error, Packet};
use oxideav_mkv::demux::MkvDemuxer;
use std::sync::{Arc, Mutex};

enum Reader {
    Matroska(Box<MkvDemuxer>),
    Other(Box<dyn Demuxer>),
}
type Idle = Arc<Mutex<Option<(Reader, String)>>>;

/// Keep the typed Matroska interface: plain Packet does not carry CodecDelay
/// or DiscardPadding. Return idle indexed readers only to the same open media.
pub struct PlaybackInput {
    reader: Option<Reader>,
    pub(crate) label: String,
    idle: Option<Idle>,
    lookahead: Option<(Result<Packet, Error>, bool)>,
    padding: i64,
}
impl PlaybackInput {
    pub(super) fn into_parts(mut self) -> (Box<dyn Demuxer>, String) {
        self.idle = None;
        let reader: Box<dyn Demuxer> = match self.reader.take().unwrap() {
            Reader::Matroska(m) => m,
            Reader::Other(d) => d,
        };
        (reader, std::mem::take(&mut self.label))
    }

    pub(super) fn new(reader: Box<dyn Demuxer>, label: String) -> Self {
        Self {
            reader: Some(Reader::Other(reader)),
            label,
            lookahead: None,
            padding: 0,
            idle: None,
        }
    }
    pub(super) fn matroska(reader: MkvDemuxer) -> Self {
        let label = reader.ebml_header().doc_type.clone();
        Self {
            reader: Some(Reader::Matroska(Box::new(reader))),
            label,
            lookahead: None,
            padding: 0,
            idle: None,
        }
    }
    // Laces share the same Arc<BlockGroupMeta>. Peek only on padded blocks
    // to trim the last frame (positive) or the first frame (negative) once.
    pub(crate) fn next_packet(&mut self) -> Result<Packet, Error> {
        let Some(Reader::Matroska(m)) = &mut self.reader else {
            return self.as_mut().next_packet();
        };
        let (packet, continuation) = self
            .lookahead
            .take()
            .unwrap_or_else(|| (m.next_packet(), false));
        let packet = packet?;
        self.padding = 0;
        if let Some(meta) = m.block_group_meta()
            && let Some(pad) = meta.discard_padding()
            && pad != 0
        {
            let group = std::ptr::from_ref(meta);
            let next = m.next_packet();
            let same = next.is_ok() && m.block_group_meta().is_some_and(|b| std::ptr::eq(group, b));
            self.lookahead = Some((next, same));
            if (pad > 0 && !same) || (pad < 0 && !continuation) {
                self.padding = pad;
            }
        }
        Ok(packet)
    }
    pub(crate) fn seek_to(&mut self, index: u32, ticks: i64) -> Result<i64, Error> {
        self.lookahead = None;
        self.padding = 0;
        self.as_mut().seek_to(index, ticks)
    }
    pub(crate) fn audio_timing(&self, index: u32) -> (f64, f64) {
        let Some(Reader::Matroska(m)) = &self.reader else {
            return (0., 0.);
        };
        let delay = m.track_codec_timing(index).map_or(0, |t| t.codec_delay());
        (delay as f64 / 1e9, self.padding as f64 / 1e9)
    }
    pub(crate) fn as_mut(&mut self) -> &mut dyn Demuxer {
        &mut **self
    }
}
impl std::ops::Deref for PlaybackInput {
    type Target = dyn Demuxer;
    fn deref(&self) -> &Self::Target {
        match self.reader.as_ref().unwrap() {
            Reader::Matroska(m) => m.as_ref(),
            Reader::Other(d) => d.as_ref(),
        }
    }
}
impl std::ops::DerefMut for PlaybackInput {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self.reader.as_mut().unwrap() {
            Reader::Matroska(m) => m.as_mut(),
            Reader::Other(d) => d.as_mut(),
        }
    }
}
impl Drop for PlaybackInput {
    fn drop(&mut self) {
        if !std::thread::panicking()
            && let Some(cache) = &self.idle
            && let Ok(mut idle) = cache.lock()
            && idle.is_none()
        {
            *idle = Some((self.reader.take().unwrap(), std::mem::take(&mut self.label)));
        }
    }
}
pub(crate) struct CachedSource {
    source: Arc<dyn MediaSource>,
    idle: Idle,
}
impl CachedSource {
    pub fn new(source: Arc<dyn MediaSource>) -> Self {
        Self {
            source,
            idle: Default::default(),
        }
    }
}
impl MediaSource for CachedSource {
    fn remote(&self) -> bool {
        self.source.remote()
    }
    fn title(&self) -> String {
        self.source.title()
    }
    fn extension(&self) -> Option<&str> {
        self.source.extension()
    }
    fn reader(&self) -> Result<Box<dyn ReadSeek>> {
        self.source.reader()
    }
    fn byte_len(&self) -> Option<u64> {
        self.source.byte_len()
    }
    fn sidecar(&self) -> Option<PathBuf> {
        self.source.sidecar()
    }
    fn open_demuxer(&self, ctx: &RuntimeContext) -> Result<Box<dyn Demuxer>> {
        self.source.open_demuxer(ctx)
    }
    fn playback_input(&self, ctx: &RuntimeContext, seek: bool) -> Result<PlaybackInput> {
        // Only borrow a used reader if the caller will reposition it before reading.
        if seek
            && let Some((reader, label)) = self
                .idle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        {
            return Ok(PlaybackInput {
                reader: Some(reader),
                label,
                lookahead: None,
                padding: 0,
                idle: Some(self.idle.clone()),
            });
        }
        let mut input = self.source.playback_input(ctx, seek)?;
        if matches!(input.format_name(), "matroska" | "mp4" | "mov") {
            input.idle = Some(self.idle.clone());
        }
        Ok(input)
    }
}
