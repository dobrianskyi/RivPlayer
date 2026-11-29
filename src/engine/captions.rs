mod bitmap;

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result, ensure};
use oxideav_core::{Error, MediaType};

use super::decode::seconds;
use crate::source::{self, MediaSource};

pub use bitmap::BitmapFrame;
use bitmap::BitmapTrack;

pub enum Sidecar {
    Text(Vec<Cue>),
    Bitmap(Box<BitmapTrack>),
}

impl Sidecar {
    pub(super) fn cues(&self) -> &[Cue] {
        match self {
            Self::Text(cues) => cues,
            Self::Bitmap(track) => track.cues(),
        }
    }
}

pub(super) fn transcript(
    source: &dyn MediaSource,
    origin: f64,
    cancel: &AtomicBool,
) -> Result<HashMap<u32, Vec<Cue>>> {
    let mut demux = source.open_demuxer(&source::runtime())?;
    let codecs: HashMap<_, _> = demux
        .streams()
        .iter()
        .filter(|s| {
            s.params.media_type == MediaType::Subtitle && supported(s.params.codec_id.as_str())
        })
        .map(|s| (s.index, s.params.codec_id.to_string()))
        .collect();
    if codecs.is_empty() {
        return Ok(HashMap::new());
    }
    demux.set_active_streams(&codecs.keys().copied().collect::<Vec<_>>());
    let mut tracks: HashMap<u32, Vec<Cue>> = HashMap::new();
    let mut entries = 0;
    let mut bytes = 0;
    while !cancel.load(Ordering::Relaxed) {
        let packet = match demux.next_packet() {
            Ok(packet) => packet,
            Err(Error::Eof) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.flags.header || packet.flags.discard {
            continue;
        }
        if let Some(codec) = codecs.get(&packet.stream_index)
            && let Some(pts) = packet.pts.or(packet.dts)
        {
            let time = seconds(pts, packet.time_base) - origin;
            let length = packet
                .duration
                .map_or(3.0, |d| seconds(d, packet.time_base));
            ensure!(
                packet.data.len() <= 1024 * 1024,
                "Subtitle packet is larger than 1 MiB"
            );
            if let Some(cue) = embedded(codec, &packet.data, time, time + length) {
                entries += 1;
                bytes += cue.text.len();
                ensure!(
                    entries <= 200_000 && bytes <= 32 * 1024 * 1024,
                    "Subtitle transcript is too large"
                );
                tracks.entry(packet.stream_index).or_default().push(cue);
            }
        }
    }
    for cues in tracks.values_mut() {
        cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
    Ok(tracks)
}

pub fn active_cue(cues: &[Cue], time: f64) -> Option<usize> {
    let until = cues.partition_point(|cue| cue.start <= time);
    (0..until).rev().find(|&i| cues[i].end > time)
}

pub fn load_sidecar(path: &Path) -> Result<Sidecar> {
    if let Some(track) = BitmapTrack::open(path)? {
        Ok(Sidecar::Bitmap(Box::new(track)))
    } else {
        read_sidecar(path).map(Sidecar::Text)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

pub fn read_sidecar(path: &Path) -> Result<Vec<Cue>> {
    let text = read_text(path)?;
    let text = text.trim_start_matches('\u{feff}');
    let mut cues = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ass") || ext.eq_ignore_ascii_case("ssa"))
    {
        ass_sidecar(text)
    } else {
        text.replace("\r\n", "\n")
            .replace('\r', "\n")
            .split("\n\n")
            .filter_map(|block| timed_block(block).map(|block| block.cue))
            .collect()
    };
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    ensure!(!cues.is_empty(), "No timed subtitles in {}", path.display());
    Ok(cues)
}

const MAX_SIDECAR_BYTES: usize = 8 * 1024 * 1024;

fn read_text(path: &Path) -> Result<String> {
    let mut text = String::new();
    File::open(path)?
        .take(MAX_SIDECAR_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    ensure!(
        text.len() <= MAX_SIDECAR_BYTES,
        "Subtitle file is larger than 8 MiB"
    );
    Ok(text)
}

struct TimedBlock {
    cue: Cue,
    end_time: Range<usize>,
    text: Range<usize>,
}

fn timed_block(block: &str) -> Option<TimedBlock> {
    let mut offset = 0;
    let timing = block.split_inclusive('\n').find(|line| {
        offset += line.len();
        line.contains("-->")
    })?;
    let (start, end) = timing.split_once("-->")?;
    let end = end.trim_start();
    let end_time = end.split_whitespace().next()?;
    let end_offset = offset - end.len();
    let body = block[offset..].trim_end_matches('\n');
    let cue = cue(
        parse_time(start.trim())?,
        parse_time(end_time)?,
        plain(body),
    )?;
    Some(TimedBlock {
        cue,
        end_time: end_offset..end_offset + end_time.len(),
        text: offset..offset + body.len(),
    })
}

pub fn save_cue_edit(
    video: &Path,
    sidecar: Option<&Path>,
    cues: &[Cue],
    range: Range<usize>,
    text: &str,
) -> Result<PathBuf> {
    let text = text.trim();
    ensure!(!text.is_empty(), "Enter some subtitle text");
    let originals = cues
        .get(range.clone())
        .filter(|cues| !cues.is_empty())
        .context("Subtitle lines are unavailable")?;
    let end = originals
        .iter()
        .map(|cue| cue.end)
        .fold(originals[0].end, f64::max);
    if let Some(path) = sidecar.filter(|path| {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
    }) {
        let target = path.canonicalize().context("Locating the subtitle file")?;
        let raw = read_text(&target).context("Reading the subtitle file")?;
        let edited = replace_srt_cues(&raw, range, originals, text, end)?;
        let mut file = stage_srt(&target, &edited)?;
        file.as_file_mut()
            .set_permissions(fs::metadata(&target)?.permissions())?;
        ensure!(
            read_text(&target)? == raw,
            "The subtitle file changed on disk. Reopen it and try again."
        );
        file.persist(&target)
            .context("Replacing the subtitle file")?;
        return Ok(path.to_owned());
    }

    let remaining = cues
        .iter()
        .enumerate()
        .filter(|(i, _)| *i <= range.start || *i >= range.end);
    save_srt_copy(
        video,
        "edited",
        remaining.map(|(i, cue)| {
            if i == range.start {
                (cue.start, end, text)
            } else {
                (cue.start, cue.end, cue.text.as_str())
            }
        }),
    )
}

pub fn save_srt_copy<'a>(
    video: &Path,
    suffix: &str,
    cues: impl Iterator<Item = (f64, f64, &'a str)>,
) -> Result<PathBuf> {
    let mut output = String::new();
    for (index, (start, end, text)) in cues.enumerate() {
        output.push_str(&srt_block(index, start, end, text));
    }
    let mut file = stage_srt(video, &output)?;
    for revision in 1.. {
        let extension = if revision == 1 {
            format!("{suffix}.srt")
        } else {
            format!("{suffix}-{revision}.srt")
        };
        let path = video.with_extension(extension);
        match file.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                file = error.file;
            }
            Err(error) => return Err(error).context("Saving the subtitle file"),
        }
    }
    unreachable!()
}

pub fn srt_block(index: usize, start: f64, end: f64, text: &str) -> String {
    let start = (start * 1000.0).round() as u64;
    let end = ((end * 1000.0).round() as u64).max(start.saturating_add(1));
    format!(
        "{}\n{} --> {}\n{}\n\n",
        index + 1,
        srt_time(start),
        srt_time(end),
        srt_payload(text, "\n")
    )
}

fn replace_srt_cues(
    raw: &str,
    range: Range<usize>,
    originals: &[Cue],
    text: &str,
    end: f64,
) -> Result<String> {
    let body = raw.trim_start_matches('\u{feff}');
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    let mut offset = 0;
    let mut blocks = Vec::new();
    for block in normalized.split("\n\n") {
        if let Some(parsed) = timed_block(block) {
            let after_block = (offset + block.len() + 2).min(normalized.len());
            blocks.push((parsed, offset..after_block));
        }
        offset += block.len() + 2;
    }
    blocks.sort_by(|(a, _), (b, _)| a.cue.start.total_cmp(&b.cue.start));
    let selected = blocks
        .get(range)
        .filter(|blocks| blocks.iter().map(|(b, _)| &b.cue).eq(originals))
        .context("The selected subtitles changed on disk. Reopen the file and try again.")?;
    let (first, first_range) = &selected[0];
    let absolute =
        |range: &Range<usize>| first_range.start + range.start..first_range.start + range.end;
    let mut edits = vec![(absolute(&first.text), srt_payload(text, "\n"))];
    if end != first.cue.end {
        edits.push((
            absolute(&first.end_time),
            srt_time((end * 1000.0).round() as u64),
        ));
    }
    for (_, removed) in &selected[1..] {
        edits.push((removed.clone(), String::new()));
    }
    edits.sort_by_key(|(range, _)| range.start);

    // Translate normalized byte offsets back to the source, keeping its line endings.
    let mut newlines = body.match_indices("\r\n").peekable();
    let mut removed = 0;
    let mut source_offset = |offset| {
        while newlines.peek().is_some_and(|(i, _)| *i < offset + removed) {
            newlines.next();
            removed += 1;
        }
        offset + removed + raw.len() - body.len()
    };
    let mut edited = String::with_capacity(raw.len());
    let mut previous = 0;
    for (range, replacement) in edits {
        let start = source_offset(range.start);
        let end = source_offset(range.end);
        edited.push_str(&raw[previous..start]);
        if replacement.contains('\n') && raw[..start].ends_with("\r\n") {
            edited.push_str(&replacement.replace('\n', "\r\n"));
        } else if replacement.contains('\n') && raw[..start].ends_with('\r') {
            edited.push_str(&replacement.replace('\n', "\r"));
        } else {
            edited.push_str(&replacement);
        }
        previous = end;
    }
    edited.push_str(&raw[previous..]);
    Ok(edited)
}

fn srt_payload(text: &str, line_break: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(|line| {
            if line.trim().is_empty() {
                "&nbsp;".to_owned()
            } else {
                line.replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
                    .replace('{', "&#123;")
                    .replace('}', "&#125;")
            }
        })
        .collect::<Vec<_>>()
        .join(line_break)
}

fn srt_time(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        milliseconds % 1000
    )
}

fn stage_srt(path: &Path, text: &str) -> Result<tempfile::NamedTempFile> {
    ensure!(
        text.len() <= MAX_SIDECAR_BYTES,
        "Subtitle file is larger than 8 MiB"
    );
    let directory = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file =
        tempfile::NamedTempFile::new_in(directory).context("Creating a temporary subtitle file")?;
    file.write_all(text.as_bytes())
        .context("Writing subtitles")?;
    file.as_file().sync_all().context("Saving subtitles")?;
    Ok(file)
}

fn ass_sidecar(text: &str) -> Vec<Cue> {
    // ASS and SSA share these positions in the default dialogue format.
    let (mut start, mut end, mut fields) = (1, 2, 10);
    let mut events = false;
    let mut cues = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            events = line.eq_ignore_ascii_case("[Events]");
        }
        let Some((kind, value)) = line.split_once(':').filter(|_| events) else {
            continue;
        };
        if kind.eq_ignore_ascii_case("Format") {
            let names: Vec<_> = value.split(',').map(str::trim).collect();
            if let Some(first) = names.iter().position(|s| s.eq_ignore_ascii_case("Start"))
                && let Some(last) = names.iter().position(|s| s.eq_ignore_ascii_case("End"))
                && names.last().is_some_and(|s| s.eq_ignore_ascii_case("Text"))
                && first < names.len() - 1
                && last < names.len() - 1
            {
                (start, end, fields) = (first, last, names.len());
            }
        } else if kind.eq_ignore_ascii_case("Dialogue") {
            let values: Vec<_> = value.splitn(fields, ',').collect();
            if let [.., body] = values.as_slice()
                && values.len() == fields
                && let Some(first) = parse_time(values[start].trim())
                && let Some(last) = parse_time(values[end].trim())
                && let Some(cue) = cue(first, last, ass_text(body))
            {
                cues.push(cue);
            }
        }
    }
    cues
}

fn parse_time(value: &str) -> Option<f64> {
    let mut parts = value.rsplit(':');
    let seconds: f64 = parts.next()?.replace(',', ".").parse().ok()?;
    let minutes: u32 = parts.next()?.parse().ok()?;
    let hours: u32 = parts.next().map_or(Some(0), |v| v.parse().ok())?;
    (parts.next().is_none() && (0.0..60.0).contains(&seconds))
        .then_some(f64::from(hours) * 3600.0 + f64::from(minutes) * 60.0 + seconds)
}

pub fn supported(id: &str) -> bool {
    matches!(
        id,
        "subrip" | "webvtt" | "mov_text" | "text" | "ass" | "ssa" | "sbtt" | "stxt"
    )
}

pub fn embedded(id: &str, bytes: &[u8], start: f64, end: f64) -> Option<Cue> {
    let text = match id {
        "mov_text" | "text" => {
            let size = u16::from_be_bytes([*bytes.first()?, *bytes.get(1)?]) as usize;
            let data = bytes.get(2..2 + size)?;
            if data.starts_with(&[0xfe, 0xff]) || data.starts_with(&[0xff, 0xfe]) {
                let be = data[0] == 0xfe;
                let words: Vec<_> = data[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| {
                        if be {
                            u16::from_be_bytes([b[0], b[1]])
                        } else {
                            u16::from_le_bytes([b[0], b[1]])
                        }
                    })
                    .collect();
                String::from_utf16_lossy(&words)
            } else {
                String::from_utf8_lossy(data).into_owned()
            }
        }
        "ass" | "ssa" => {
            let text = String::from_utf8_lossy(bytes);
            return cue(start, end, ass_text(text.splitn(9, ',').nth(8)?));
        }
        "webvtt" if bytes.get(4..8) == Some(b"vttc") || bytes.get(4..8) == Some(b"vtte") => {
            atoms(bytes)
                .filter(|(tag, _)| *tag == b"vttc")
                .flat_map(|(_, body)| atoms(body))
                .filter(|(tag, _)| *tag == b"payl")
                .map(|(_, payload)| String::from_utf8_lossy(payload))
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    cue(start, end, plain(&text))
}

fn ass_text(text: &str) -> String {
    plain(
        &text
            .replace("\\N", "\n")
            .replace("\\n", "\n")
            .replace("\\h", " "),
    )
}

fn atoms(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let tag = bytes.get(4..8)?;
        let body = bytes.get(8..size)?;
        bytes = bytes.get(size..)?;
        Some((tag, body))
    })
}

fn plain(text: &str) -> String {
    let mut end = None;
    let mut output = String::new();
    for c in text.chars() {
        match (end, c) {
            (None, '<') => end = Some('>'),
            (None, '{') => end = Some('}'),
            (Some(stop), c) if stop == c => end = None,
            (None, c) if !c.is_control() || c == '\n' => output.push(c),
            _ => {}
        }
    }
    output
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&#123;", "{")
        .replace("&#125;", "}")
        .replace("&amp;", "&")
}

fn cue(start: f64, end: f64, text: String) -> Option<Cue> {
    let text = text.trim();
    (end > start && !text.is_empty()).then(|| Cue {
        start,
        end,
        text: text.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_only_the_selected_srt_text_and_matches_transcript_order() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let video = directory.path().join("video.mkv");
        let path = video.with_extension("srt");
        let raw = "\u{feff}2\r\n00:00:05,000 --> 00:00:06,000\r\n<i>Оставить</i>\r\n\r\n1\r\n00:00:01,000 --> 00:00:02,000\r\nБыло\r\nДве строки\r\n";
        fs::write(&path, raw)?;
        let cues = read_sidecar(&path)?;
        let new_text = "Стало <да> & {нет}\nЕщё строка";
        assert_eq!(
            save_cue_edit(&video, Some(&path), &cues, 0..1, new_text)?,
            path
        );
        assert_eq!(
            fs::read_to_string(&path)?,
            raw.replace(
                "Было\r\nДве строки",
                "Стало &lt;да&gt; &amp; &#123;нет&#125;\r\nЕщё строка",
            )
        );
        let edited = read_sidecar(&path)?;
        assert_eq!(edited[0].text, new_text);
        assert_eq!((edited[0].start, edited[0].end), (1.0, 2.0));
        assert_eq!(edited[1], cues[1]);
        assert!(save_cue_edit(&video, Some(&path), &cues, 0..1, "A stale edit").is_err());
        assert_eq!(read_sidecar(&path)?, edited);
        Ok(())
    }

    #[test]
    fn merges_adjacent_cues_in_playback_order_and_preserves_other_srt_blocks() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let video = directory.path().join("video.mkv");
        let path = video.with_extension("srt");
        let raw = "\u{feff}3\r\n00:00:03,000 --> 00:00:04,000\r\nмир\r\n\r\n4\r\n00:00:08,000 --> 00:00:09,000\r\n<i>Оставить</i>\r\n\r\n2\r\n00:00:02,000 --> 00:00:07,000\r\nтебе\r\n\r\n1\r\n00:00:01,000 --> 00:00:01,900 X1:10\r\nПривет\r\n";
        fs::write(&path, raw)?;
        let cues = read_sidecar(&path)?;
        let changed = raw.replace("тебе", "друг");
        fs::write(&path, &changed)?;
        assert!(save_cue_edit(&video, Some(&path), &cues, 0..3, "Привет тебе мир").is_err());
        assert_eq!(fs::read_to_string(&path)?, changed);

        fs::write(&path, raw)?;
        assert_eq!(
            save_cue_edit(&video, Some(&path), &cues, 0..3, "Привет тебе, мир!")?,
            path
        );
        assert_eq!(
            fs::read_to_string(&path)?,
            "\u{feff}4\r\n00:00:08,000 --> 00:00:09,000\r\n<i>Оставить</i>\r\n\r\n1\r\n00:00:01,000 --> 00:00:07,000 X1:10\r\nПривет тебе, мир!\r\n"
        );
        let edited = read_sidecar(&path)?;
        assert_eq!(edited.len(), 2);
        assert_eq!((edited[0].start, edited[0].end), (1.0, 7.0));
        assert_eq!(edited[1], cues[3]);
        Ok(())
    }

    #[test]
    fn exports_an_edited_copy_with_the_same_cue_timings() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let video = directory.path().join("video.mkv");
        let vtt = video.with_extension("vtt");
        let original = "WEBVTT\n\n00:01.000 --> 00:02.000\nFirst\n\n00:03.000 --> 00:04.000\nSecond\n\n00:04.000 --> 00:06.000\nThird\n";
        fs::write(&vtt, original)?;
        fs::write(video.with_extension("edited.srt"), "Already there")?;
        let mut cues = read_sidecar(&vtt)?;
        let path = save_cue_edit(&video, Some(&vtt), &cues, 1..3, "Edited")?;
        cues[1].end = cues[2].end;
        cues[1].text = "Edited".into();
        cues.pop();
        assert_eq!(read_sidecar(&path)?, cues);
        assert_eq!(path, video.with_extension("edited-2.srt"));
        assert_eq!(fs::read_to_string(&vtt)?, original);
        assert_eq!(
            fs::read_to_string(video.with_extension("edited.srt"))?,
            "Already there"
        );
        Ok(())
    }
}
