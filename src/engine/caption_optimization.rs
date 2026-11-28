use std::path::{Path, PathBuf};

use anyhow::Result;

use super::captions::{Cue, save_srt_copy};

const MAX_GROUP: usize = 3;
const MAX_GAP: f64 = 0.5;
const MAX_DURATION: f64 = 6.0;
const LINE_WIDTH: usize = 42;

pub struct OptimizedCaptions {
    pub cues: Vec<Cue>,
}

#[derive(Default)]
struct Choice {
    score: i64,
    merge: Option<(usize, Cue)>,
}

impl OptimizedCaptions {
    pub fn new(cues: &[Cue], mut report: impl FnMut(u8)) -> Self {
        let mut choices: Vec<_> = (0..=cues.len()).map(|_| Choice::default()).collect();
        let mut percent = 0;
        for i in (0..cues.len()).rev() {
            choices[i].score = choices[i + 1].score;
            for end in i + 2..=(i + MAX_GROUP).min(cues.len()) {
                if let Some((cue, gain)) = candidate(&cues[i..end]) {
                    let score = gain + choices[end].score;
                    if score > choices[i].score {
                        choices[i] = Choice {
                            score,
                            merge: Some((end, cue)),
                        };
                    }
                }
            }
            let processed = ((cues.len() - i) * 90 / cues.len()) as u8;
            if processed > percent {
                percent = processed;
                report(percent);
            }
        }

        let mut result = Self {
            cues: Vec::with_capacity(cues.len()),
        };
        let mut i = 0;
        while i < cues.len() {
            if let Some((end, cue)) = choices[i].merge.take() {
                result.cues.push(cue);
                i = end;
            } else {
                result.cues.push(cues[i].clone());
                i += 1;
            }
        }
        report(100);
        result
    }

    pub fn save(&self, video: &Path) -> Result<PathBuf> {
        save_srt_copy(
            video,
            "optimized",
            self.cues
                .iter()
                .map(|cue| (cue.start, cue.end, cue.text.as_str())),
        )
    }
}

fn candidate(group: &[Cue]) -> Option<(Cue, i64)> {
    let start = group[0].start;
    let end = group.last()?.end;
    if end - start > MAX_DURATION + 1e-6
        || group
            .windows(2)
            .any(|pair| !(-1e-6..=MAX_GAP + 1e-6).contains(&(pair[1].start - pair[0].end)))
    {
        return None;
    }
    let visible: Vec<_> = group.iter().filter(|cue| !is_filler(&cue.text)).collect();
    let (first, last) = (visible.first()?, visible.last()?);
    if visible.iter().any(|cue| {
        cue.text
            .trim_start()
            .starts_with(['-', '‐', '–', '—', '♪', '♫'])
    }) {
        return None;
    }
    let fillers = group.len() - visible.len();
    let fragments = if visible.len() == 1 {
        0
    } else {
        let fragments = visible.iter().filter(|cue| is_fragment(&cue.text)).count();
        if fragments == 0
            || visible.windows(2).any(|pair| {
                ends_sentence(&pair[0].text)
                    || !pair[1]
                        .text
                        .trim_start()
                        .chars()
                        .next()
                        .is_some_and(char::is_lowercase)
            })
        {
            return None;
        }
        fragments
    };
    let text = visible
        .iter()
        .flat_map(|cue| cue.text.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    let text = wrap(&text)?;
    // Prefer absorbing fragments and fillers. Break ties with fewer joins and less time added
    // before or after the spoken text when a neighboring filler can fit on either side.
    let added_time = ((first.start - start + end - last.end) * 1000.0).round() as i64;
    let score = (4 * fragments as i64 + 6 * fillers as i64 - (group.len() - 1) as i64) * 1000
        - added_time / 8;
    Some((Cue { start, end, text }, score))
}

fn is_filler(text: &str) -> bool {
    let noise: String = text
        .chars()
        .filter(|ch| {
            !ch.is_whitespace() && !matches!(ch, '-' | '‐' | '‑' | '–' | '—' | '.' | ',' | '…')
        })
        .flat_map(char::to_lowercase)
        .collect();
    matches!(noise.as_str(), "эм" | "ээм" | "um" | "uh" | "äh" | "ähm")
        || !noise.is_empty() && noise.chars().all(|ch| ch == 'э')
        || noise.starts_with("мм") && noise.chars().all(|ch| ch == 'м')
}

fn is_fragment(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    if words.take(2).count() == 2 {
        return false;
    }
    let word = first
        .trim_matches(|ch: char| !ch.is_alphabetic())
        .to_lowercase();
    !matches!(
        word.as_str(),
        "да" | "нет" | "ага" | "yes" | "no" | "yeah" | "ja" | "nein"
    ) && (first.chars().next().is_some_and(char::is_lowercase)
        || matches!(
            word.as_str(),
            "и" | "но"
                | "а"
                | "так"
                | "далее"
                | "поэтому"
                | "and"
                | "but"
                | "or"
                | "so"
                | "und"
                | "aber"
                | "oder"
        ))
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end()
        .trim_end_matches(['»', '”', '"', '\'', ')'])
        .ends_with(['.', '?', '!', '…'])
}

fn wrap(text: &str) -> Option<String> {
    let length = text.chars().count();
    if length <= LINE_WIDTH {
        return Some(text.to_owned());
    }
    if length > 2 * LINE_WIDTH + 1 {
        return None;
    }
    let (_, (boundary, _)) = text
        .char_indices()
        .enumerate()
        .filter(|&(i, (_, ch))| ch == ' ' && i <= LINE_WIDTH && length - i - 1 <= LINE_WIDTH)
        .min_by_key(|&(i, (byte, _))| {
            let imbalance = i.abs_diff(length - i - 1);
            let break_cost = if text[..byte].ends_with([',', ':', ';']) {
                0
            } else {
                5
            };
            imbalance + break_cost
        })?;
    Some(format!("{}\n{}", &text[..boundary], &text[boundary + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::read_sidecar;

    fn cue(start: f64, end: f64, text: &str) -> Cue {
        Cue {
            start,
            end,
            text: text.to_owned(),
        }
    }

    #[test]
    fn merges_fragments_and_absorbs_filler_time_without_bridging_long_gaps() {
        let input = [
            cue(1.0, 2.0, "они"),
            cue(2.44, 3.5, "гласят."),
            cue(3.58, 4.5, "Э-э-э,"),
            cue(5.6, 7.0, "Продолжим."),
            cue(29.0, 30.3, "Да."),
            cue(30.4, 31.2, "Нет."),
            cue(35.0, 36.0, "А"),
        ];
        let mut progress = Vec::new();
        let result = OptimizedCaptions::new(&input, |percent| progress.push(percent));
        assert!(progress.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(progress.last(), Some(&100));
        assert_eq!(
            result.cues,
            [
                cue(1.0, 4.5, "они гласят."),
                input[3].clone(),
                input[4].clone(),
                input[5].clone(),
                input[6].clone()
            ]
        );
    }

    #[test]
    fn refuses_to_extend_through_a_long_gap_or_into_a_different_speaker() {
        let input = [
            cue(0.0, 1.0, "Продолжим."),
            cue(2.0, 3.0, "ммм"),
            cue(5.3, 6.3, "— Ответ"),
        ];
        let result = OptimizedCaptions::new(&input, |_| {});
        assert_eq!(result.cues, input);
        assert!(wrap(&"абвгд ".repeat(15)).is_none());
    }

    #[test]
    fn saves_numbered_copies_that_roundtrip_without_overwriting_existing_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("video.mkv");
        let original = video.with_extension("srt");
        let older_copy = video.with_extension("optimized.srt");
        std::fs::write(&original, "original")?;
        std::fs::write(&older_copy, "older copy")?;
        let result =
            OptimizedCaptions::new(&[cue(0.0, 1.0, "Но"), cue(1.25, 3.0, "продолжим.")], |_| {});
        let path = result.save(&video)?;
        assert_eq!(path, video.with_extension("optimized-2.srt"));
        assert_eq!(read_sidecar(&path)?, result.cues);
        assert_eq!(std::fs::read_to_string(original)?, "original");
        assert_eq!(std::fs::read_to_string(older_copy)?, "older copy");
        Ok(())
    }
}
