use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, LazyLock},
};

use eframe::egui::{self, Color32, FontId, TextFormat, text::LayoutJob};
use rivplayer::engine::Cue;

pub const BANDS: [(&str, Color32); 6] = [
    ("1–1,000", Color32::from_rgb(116, 239, 145)),
    ("1,001–2,000", Color32::from_rgb(100, 218, 255)),
    ("2,001–3,000", Color32::from_rgb(255, 223, 107)),
    ("3,001–4,000", Color32::from_rgb(255, 163, 103)),
    ("4,001–5,000", Color32::from_rgb(211, 160, 255)),
    ("Outside top 5,000", Color32::from_rgb(255, 146, 180)),
];

/// Band of each word of the shared learner list (10,099 words); words
/// beyond 5,000 share the last band with words outside the list.
static INDEX: LazyLock<HashMap<Arc<str>, usize>> = LazyLock::new(|| {
    super::dictionary::rows::<1>("SELECT word FROM frequency ORDER BY rank")
        .into_iter()
        .enumerate()
        .map(|(rank, [word])| (word, (rank / 1000).min(BANDS.len() - 1)))
        .collect()
});

/// Forms counted under a list headword (went -> go, shoes -> shoe).
static ALIASES: LazyLock<HashMap<Arc<str>, Arc<str>>> = LazyLock::new(|| {
    super::dictionary::rows::<2>("SELECT form,base FROM frequency_aliases")
        .into_iter()
        .map(|[form, base]| (form, base))
        .collect()
});

fn band(word: &str) -> usize {
    let word = word.to_lowercase().replace('’', "'");
    let find = |word: &str| {
        INDEX
            .get(word)
            .or_else(|| ALIASES.get(word).and_then(|base| INDEX.get(base)))
            .copied()
    };
    if let Some(group) = find(&word) {
        return group;
    }
    // A contraction is as common as the rarer of its two words: don't = do + not.
    if let Some(split) = word.find('\'') {
        let (base, suffix) = word.split_at(split);
        let (base, other) = match (base, suffix) {
            ("ca", "'t") => ("can", "not"),
            ("wo", "'t") => ("will", "not"),
            ("sha", "'t") => ("shall", "not"),
            (base, "'t") => (base.strip_suffix('n').unwrap_or(base), "not"),
            (base, "'m" | "'re" | "'s") => (base, "be"),
            (base, "'ve") => (base, "have"),
            (base, "'ll") => (base, "will"),
            (base, "'d") => (base, "would"),
            _ => return BANDS.len() - 1,
        };
        if let (Some(a), Some(b)) = (find(base), find(other)) {
            return a.max(b);
        }
    }
    BANDS.len() - 1
}

pub(super) fn words(line: &str) -> impl Iterator<Item = (Range<usize>, usize)> + '_ {
    let mut chars = line.char_indices().peekable();
    std::iter::from_fn(move || {
        let (start, _) = chars.find(|(_, ch)| ch.is_alphabetic())?;
        while let Some(&(_, ch)) = chars.peek() {
            if !ch.is_alphabetic()
                && !(matches!(ch, '\'' | '’')
                    && chars
                        .clone()
                        .nth(1)
                        .is_some_and(|(_, next)| next.is_alphabetic()))
            {
                break;
            }
            chars.next();
        }
        let end = chars.peek().map_or(line.len(), |(i, _)| *i);
        Some((start..end, band(&line[start..end])))
    })
}

pub fn layout(line: &str, font: FontId, width: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    let mut end = 0;
    for (range, band) in words(line) {
        job.append(
            &line[end..range.start],
            0.,
            TextFormat::simple(font.clone(), Color32::WHITE),
        );
        end = range.end;
        job.append(
            &line[range],
            0.,
            TextFormat::simple(font.clone(), BANDS[band].1),
        );
    }
    job.append(&line[end..], 0., TextFormat::simple(font, Color32::WHITE));
    job
}

/// Paint the key above the first subtitle and return its top for toolbar placement.
pub fn paint_legend(ui: &egui::Ui, rect: egui::Rect, bottom: f32) -> f32 {
    use eframe::egui::{Rect, pos2, vec2};
    let p = ui.painter();
    let labels = BANDS.map(|(label, color)| {
        (
            p.layout_no_wrap(label.into(), FontId::proportional(12.), Color32::WHITE),
            color,
        )
    });
    let item_width = |label: &std::sync::Arc<egui::Galley>| 12. + label.size().x;
    let available = (rect.width() - 16.).max(1.);
    let mut rows = Vec::new();
    let mut first = 0;
    let mut width = 0.;
    for (i, (label, _)) in labels.iter().enumerate() {
        let item = item_width(label);
        if i > first && width + 9. + item > available {
            rows.push((first..i, width));
            first = i;
            width = 0.;
        }
        if i > first {
            width += 9.;
        }
        width += item;
    }
    rows.push((first..labels.len(), width));
    let top = bottom - rows.len() as f32 * 18.;
    for (i, (range, width)) in rows.into_iter().enumerate() {
        let y = top + i as f32 * 18.;
        let mut x = rect.center().x - width / 2.;
        p.rect_filled(
            Rect::from_min_size(pos2(x - 5., y), vec2(width + 10., 18.)),
            3.,
            Color32::from_black_alpha(210),
        );
        for (label, color) in &labels[range] {
            p.rect_filled(
                Rect::from_min_size(pos2(x, y + 5.), vec2(8., 8.)),
                1.,
                *color,
            );
            p.galley(
                pos2(x + 12., y + (18. - label.size().y) / 2.),
                label.clone(),
                Color32::WHITE,
            );
            x += item_width(label) + 9.;
        }
    }
    top
}

pub fn count(cues: &[Cue]) -> [usize; 6] {
    let mut counts = [0; 6];
    for cue in cues {
        let (english, _) = super::study::lines(&cue.text);
        for (_, band) in words(&english) {
            counts[band] += 1;
        }
    }
    counts
}

#[test]
fn counts_spoken_forms_and_preserves_the_rendered_line() {
    assert!(INDEX.len() > 10_000);
    let text = "I don’t, DON'T… xyzzzy!";
    let cue = Cue {
        start: 0.,
        end: 1.,
        text: format!("{text}\nЯ не знаю."),
    };
    assert_eq!(count(&[cue]), [3, 0, 0, 0, 0, 1]);
    assert_eq!(layout(text, FontId::default(), 100.).text, text);
    for (i, [word]) in super::dictionary::rows::<1>("SELECT word FROM frequency ORDER BY rank")
        .into_iter()
        .enumerate()
    {
        assert_eq!(band(&word), (i / 1000).min(BANDS.len() - 1));
    }
}

/// A vocabulary coverage estimate for this track. Each cutoff permits some
/// unfamiliar words; it is not a conversion between corpus ranks and CEFR.
pub fn estimate(counts: &[usize; 6]) -> &'static str {
    let total: usize = counts.iter().sum();
    if total == 0 {
        return "No English words found";
    }
    if total < 50 {
        return "Too little text to estimate";
    }
    let coverage = |bands: usize| counts[..bands].iter().sum::<usize>() as f64 / total as f64;
    if coverage(1) >= 0.95 {
        "A1–A2 · Beginner"
    } else if coverage(2) >= 0.95 {
        "A2–B1 · Lower intermediate"
    } else if coverage(3) >= 0.95 {
        "B1–B2 · Intermediate"
    } else if coverage(5) >= 0.95 {
        "B2 · Upper intermediate"
    } else {
        "B2–C1+ · Advanced vocabulary"
    }
}
