use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};

use super::learning::Command;

struct SenseEntry {
    pos: Arc<str>,
    translation: Arc<str>,
}

struct Reading {
    ipa: Arc<str>,
    russian: Arc<str>,
}

struct Dictionary {
    entries: HashMap<Arc<str>, Vec<SenseEntry>>,
    forms: HashMap<Arc<str>, Arc<str>>,
    ipa: HashMap<Arc<str>, Vec<(Arc<str>, Reading)>>,
}

/// Loaded from the shared dictionary database (see dictionary.rs): senses in
/// file order, explicit forms, and IPA with Russian readings per word and,
/// where the dictionary has it, per part of speech.
static DICTIONARY: LazyLock<Dictionary> = LazyLock::new(|| {
    use super::dictionary::interned_rows;
    let mut pool = Default::default();
    let mut entries = HashMap::<_, Vec<_>>::new();
    for [word, pos, translation] in
        interned_rows(&mut pool, "SELECT word,pos,meaning FROM senses ORDER BY id")
    {
        entries
            .entry(word)
            .or_default()
            .push(SenseEntry { pos, translation });
    }
    for [word, pos, translation] in interned_rows(
        &mut pool,
        "SELECT word,pos,meaning FROM glosses WHERE pos NOT IN ('artifact','proper noun') ORDER BY id",
    ) {
        let senses = entries.entry(word).or_default();
        if !senses.iter().any(|sense| sense.translation == translation) {
            senses.insert(0, SenseEntry { pos, translation });
        }
    }
    let forms = interned_rows(&mut pool, "SELECT form,lemma FROM forms")
        .into_iter()
        .map(|[form, lemma]| (form, lemma))
        .collect();
    let readings: HashMap<_, _> = interned_rows(&mut pool, "SELECT word,ipa,ru FROM pronunciation")
        .into_iter()
        .map(|[word, ipa, russian]| (word, Reading { ipa, russian }))
        .collect();
    let mut ipa = HashMap::<_, Vec<(Arc<str>, Reading)>>::new();
    for [word, pos, sense_ipa] in
        interned_rows(&mut pool, "SELECT word,pos,ipa FROM senses WHERE ipa<>''")
    {
        // The Russian reading belongs to one IPA; another one (a noun stressed
        // differently) is shown without it.
        let russian = readings
            .get(&word)
            .filter(|reading| reading.ipa == sense_ipa)
            .map(|reading| reading.russian.clone())
            .unwrap_or_default();
        let variants = ipa.entry(word).or_default();
        if !variants.iter().any(|(p, _)| p == &pos) {
            variants.push((
                pos,
                Reading {
                    ipa: sense_ipa,
                    russian,
                },
            ));
        }
    }
    // One shared key marks the reading that applies to every part of speech.
    let any: Arc<str> = "".into();
    for (word, reading) in readings {
        ipa.entry(word)
            .or_default()
            .insert(0, (any.clone(), reading));
    }
    Dictionary {
        entries,
        forms,
        ipa,
    }
});

pub fn warm_dictionary() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        rivplayer::worker::detached("dictionary", || {
            LazyLock::force(&DICTIONARY);
        });
    });
}

impl Dictionary {
    fn pronunciation(&self, spoken: &str, pos: &str) -> Option<String> {
        let word = spoken.to_ascii_lowercase().replace('’', "'");
        let find = |word: &str, pos: &str| {
            self.ipa
                .get(word)?
                .iter()
                .find(|(p, _)| p.as_ref() == pos)
                .map(|(_, r)| r)
        };
        let reading = find(&word, pos).or_else(|| find(&word, ""));
        let (ipa, russian) = if let Some(reading) = reading {
            (reading.ipa.to_string(), reading.russian.to_string())
        } else {
            let parts = word
                .split_whitespace()
                .map(|part| find(part, ""))
                .collect::<Option<Vec<_>>>()?;
            let phonemes = parts
                .iter()
                .map(|part| part.ipa.trim_matches('/'))
                .collect::<Vec<_>>()
                .join(" ");
            let russian = if parts.iter().all(|part| !part.russian.is_empty()) {
                parts
                    .iter()
                    .map(|part| part.russian.as_ref())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                String::new()
            };
            (format!("/{phonemes}/"), russian)
        };
        Some(if russian.is_empty() {
            ipa
        } else {
            format!("{ipa} · {russian}")
        })
    }

    fn lookup(&self, word: &str) -> Option<&str> {
        let exact = |key: &str| {
            self.entries
                .get_key_value(key)
                .map(|(lemma, _)| lemma.as_ref())
        };
        if let Some(lemma) = self
            .forms
            .get(word)
            .map(AsRef::as_ref)
            .or_else(|| exact(word))
        {
            return Some(lemma);
        }
        for (suffix, ending) in [
            ("'s", ""),
            ("ies", "y"),
            ("ied", "y"),
            ("ing", ""),
            ("ing", "e"),
            ("ed", ""),
            ("ed", "e"),
            ("es", ""),
            ("s", ""),
        ] {
            if let Some(base) = word.strip_suffix(suffix) {
                if let Some(lemma) = exact(&format!("{base}{ending}")) {
                    return Some(lemma);
                }
                if matches!(suffix, "ed" | "ing")
                    && base.len() >= 2
                    && base.as_bytes()[base.len() - 1] == base.as_bytes()[base.len() - 2]
                    && let Some(lemma) = exact(&base[..base.len() - 1])
                {
                    return Some(lemma);
                }
            }
        }
        None
    }
}

pub fn lines(text: &str) -> (String, String) {
    let (mut en, mut ru) = (Vec::new(), Vec::new());
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if super::subtitle_translation::Language::default_for(line)
            == super::subtitle_translation::Language::English
        {
            ru.push(line);
        } else {
            en.push(line);
        }
    }
    (en.join(" "), ru.join(" "))
}

#[derive(Default)]
pub struct CaptionWords {
    line: String,
    words: Vec<Token>,
}

impl CaptionWords {
    fn for_line(&mut self, line: &str) -> &[Token] {
        if self.line != line {
            self.words = tokens(line);
            self.line = line.to_owned();
        }
        &self.words
    }
}

struct Token {
    start: usize,
    end: usize,
    lemma: Option<&'static str>,
    sense: usize,
}

fn tokens(line: &str) -> Vec<Token> {
    let chars: Vec<_> = line.chars().collect();
    let mut result = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i;
        let mut single_end = start;
        let mut best = None;
        let mut first_lemma = None;
        for length in 1..=10 {
            while end < chars.len()
                && (chars[end].is_ascii_alphabetic()
                    || matches!(chars[end], '\'' | '’' | '-')
                        && chars.get(end + 1).is_some_and(char::is_ascii_alphabetic))
            {
                end += 1;
            }
            let word = chars[start..end]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase()
                .replace('’', "'");
            let mut found = DICTIONARY.lookup(&word);
            if length == 1 {
                single_end = end;
                first_lemma = found;
            } else if found.is_none()
                && let Some((_, tail)) = word.split_once(' ')
                && let Some(first) = first_lemma
            {
                found = DICTIONARY.lookup(&format!("{first} {tail}"));
            }
            if let Some(lemma) = found {
                best = Some((end, lemma));
            }
            if chars.get(end) != Some(&' ')
                || !chars.get(end + 1).is_some_and(char::is_ascii_alphabetic)
            {
                break;
            }
            end += 1;
        }
        i = best.map_or(single_end, |(end, _)| end);
        let lemma = best.map(|(_, lemma)| lemma);
        let prefix: String = chars[..start]
            .iter()
            .rev()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_ascii_alphabetic())
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let form = chars[start..single_end]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        let preferred = match prefix.to_ascii_lowercase().as_str() {
            "i" | "you" | "we" | "they" | "he" | "she" | "to" | "will" | "can" | "should"
            | "could" | "would" => "verb",
            "a" | "an" | "the" | "my" | "your" => "noun",
            "very" | "quite" => "adjective",
            _ if DICTIONARY.forms.contains_key(form.as_str())
                || form.ends_with("ing")
                || form.ends_with("ed") =>
            {
                "verb"
            }
            _ => "",
        };
        let sense = lemma
            .and_then(|key| DICTIONARY.entries.get(key))
            .and_then(|senses| {
                senses
                    .iter()
                    .position(|entry| entry.pos.as_ref() == preferred)
            })
            .unwrap_or(0);
        result.push(Token {
            start,
            end: i,
            lemma,
            sense,
        });
    }
    result
}

const EXPRESSION_COLOR: Color32 = Color32::from_rgb(216, 151, 255);

fn part_color(pos: &str) -> Option<Color32> {
    match pos {
        "noun" | "proper noun" => Some(Color32::from_rgb(64, 239, 118)),
        "verb" => Some(Color32::from_rgb(255, 80, 83)),
        "adjective" => Some(Color32::GOLD),
        "phraseologicalUnit" | "proverb" => Some(EXPRESSION_COLOR),
        _ => None,
    }
}

/// Meanings of a word with the first authored English example of each.
pub fn word_meanings(word: &str) -> Vec<(&'static str, String)> {
    let word = word
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
        .replace('’', "'");
    DICTIONARY
        .lookup(&word)
        .and_then(|lemma| Some((lemma, DICTIONARY.entries.get(lemma)?)))
        .map(|(lemma, entries)| {
            entries
                .iter()
                .map(|entry| {
                    let example = super::dictionary::examples(
                        lemma,
                        entry.pos.as_ref(),
                        entry.translation.as_ref(),
                    )
                    .into_iter()
                    .next()
                    .map_or(String::new(), |(en, _)| en);
                    (entry.translation.as_ref(), example)
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn pronunciation(word: &str, meaning: &str) -> Option<String> {
    let pos = DICTIONARY
        .lookup(word)
        .and_then(|lemma| DICTIONARY.entries.get(lemma))
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.translation.as_ref() == meaning)
        })
        .map_or("", |entry| entry.pos.as_ref());
    DICTIONARY.pronunciation(word, pos)
}

pub fn saved_word_heading(ui: &mut egui::Ui, word: &str, meaning: &str) -> bool {
    use super::controls::{self, Icon};
    let pronunciation = pronunciation(word, meaning);
    let font = FontId::new(15., egui::FontFamily::Name("Study phonetics".into()));
    let reading = pronunciation.as_ref().map(|text| {
        ui.painter()
            .layout_no_wrap(text.clone(), font.clone(), Color32::from_gray(230))
    });
    let mut job = super::frequency::layout(word, FontId::proportional(15.), f32::INFINITY);
    for section in &mut job.sections {
        if section.format.color != Color32::WHITE {
            section.format.underline = Stroke::new(2., section.format.color);
        }
        section.format.color = Color32::WHITE;
    }
    let word_width = ui.fonts_mut(|fonts| fonts.layout_job(job.clone()).size().x);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.), Sense::hover());
    let gap = ui.spacing().item_spacing.x;
    let remove_rect = Rect::from_min_size(pos2(row.right() - 24., row.top()), vec2(24., 26.));
    let remove = controls::named_button(ui, remove_rect, word, "Delete saved word", Icon::Remove);
    let mut right = remove_rect.left() - gap;
    if let Some(reading) = reading {
        let inline = word_width + gap + reading.size().x <= right - row.left();
        let width = if inline { reading.size().x } else { 24. };
        let area = Rect::from_min_max(pos2(right - width, row.top()), pos2(right, row.bottom()));
        if inline {
            ui.painter().galley(
                pos2(area.left(), area.center().y - reading.size().y / 2.),
                reading,
                Color32::WHITE,
            );
        } else {
            let response = ui.interact(
                area,
                ui.scope_id().with(("saved-word-reading", word)),
                Sense::hover(),
            );
            let center = area.center();
            let ink = Color32::from_gray(if response.hovered() { 255 } else { 220 });
            ui.painter()
                .circle_stroke(center, 7., Stroke::new(1.5, ink));
            ui.painter().circle_filled(center + vec2(0., -3.), 1., ink);
            ui.painter().line_segment(
                [center + vec2(0., 0.), center + vec2(0., 4.)],
                Stroke::new(1.5, ink),
            );
            response.on_hover_ui(|ui| {
                ui.label(egui::RichText::new(pronunciation.as_deref().unwrap()).font(font));
            });
        }
        right = area.left() - gap;
    }
    job.wrap.max_width = (right - row.left()).max(1.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    ui.painter().galley(
        pos2(row.left(), row.center().y - galley.size().y / 2.),
        galley,
        Color32::WHITE,
    );
    ui.interact(
        Rect::from_min_max(row.min, pos2(right.max(row.left()), row.bottom())),
        ui.scope_id().with(("saved-word", word)),
        Sense::hover(),
    )
    .on_hover_text(word);
    remove.clicked()
}

fn word_card(ui: &mut egui::Ui, token: &Token, entries: Option<&[SenseEntry]>, english: &str) {
    use super::frequency::{BANDS, words};
    use egui::RichText;
    let spoken: String = english
        .chars()
        .skip(token.start)
        .take(token.end - token.start)
        .collect();
    let bands: Vec<_> = words(&spoken).collect();
    // Give the header the card's width so short entries have a true right edge.
    let width = ui
        .available_width()
        .min(ui.ctx().content_rect().width() - 24.)
        .max(1.);
    ui.set_width(width);
    ui.horizontal(|ui| {
        ui.add(
            egui::Label::new(
                RichText::new(token.lemma.unwrap_or(&spoken))
                    .size(18.)
                    .strong(),
            )
            .wrap(),
        );
        ui.with_layout(
            egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true),
            |ui| {
                for (range, band) in bands.iter().rev() {
                    let (label, color) = BANDS[*band];
                    let text = if bands.len() > 1 {
                        format!("{} · {label}", &spoken[range.clone()])
                    } else {
                        label.into()
                    };
                    egui::Frame::new()
                        .fill(color.gamma_multiply(0.20))
                        .corner_radius(4.)
                        .inner_margin(egui::Margin::symmetric(5, 1))
                        .show(ui, |ui| {
                            ui.label(RichText::new(text).color(color).size(12.));
                        });
                }
                let pos = entries
                    .and_then(|senses| senses.get(token.sense))
                    .map_or("", |entry| entry.pos.as_ref());
                if let Some(ipa) = DICTIONARY.pronunciation(&spoken, pos) {
                    ui.label(
                        RichText::new(ipa)
                            .font(FontId::new(
                                15.,
                                egui::FontFamily::Name("Study phonetics".into()),
                            ))
                            .color(Color32::from_gray(230)),
                    );
                }
            },
        );
    });
    if let Some(entries) = entries {
        for entry in entries {
            let name = if entry.pos.as_ref() == "phraseologicalUnit" {
                "expression"
            } else {
                entry.pos.as_ref()
            };
            let color = part_color(entry.pos.as_ref()).unwrap_or(Color32::LIGHT_GRAY);
            let mut job = egui::text::LayoutJob::default();
            job.append(
                name,
                0.,
                egui::TextFormat {
                    font_id: FontId::proportional(13.),
                    color,
                    underline: Stroke::new(2., color),
                    ..Default::default()
                },
            );
            job.append(
                &format!("  {}", entry.translation.as_ref()),
                0.,
                egui::TextFormat::simple(FontId::proportional(14.), Color32::WHITE),
            );
            ui.label(job);
            // Authored bilingual pairs only (no Tatoeba): English, then Russian.
            if let Some(lemma) = token.lemma {
                for (en, ru) in super::dictionary::examples(
                    lemma,
                    entry.pos.as_ref(),
                    entry.translation.as_ref(),
                ) {
                    ui.label(RichText::new(en).italics());
                    ui.label(RichText::new(ru).color(Color32::from_gray(175)));
                }
            }
        }
    } else {
        ui.weak("No local dictionary entry");
    }
    ui.separator();
    ui.weak(english);
}

pub enum Action {
    Playback(Command),
    Speed(f64),
    ToggleTranslation,
    Save(String, String, String),
}

pub struct DisplayOptions<'a> {
    pub dual: bool,
    pub colors: bool,
    pub frequency_colors: bool,
    pub show_frequency_legend: bool,
    pub looping: bool,
    pub has_a: bool,
    pub has_b: bool,
    pub playing: bool,
    pub rate: f64,
    pub variant: Option<(&'a str, Option<super::subtitle_translation::Engine>)>,
}
pub fn paint(
    cache: &mut CaptionWords,
    ui: &egui::Ui,
    rect: Rect,
    bottom: f32,
    size: f32,
    text: &str,
    options: DisplayOptions<'_>,
) -> Option<Action> {
    let DisplayOptions {
        dual,
        colors,
        frequency_colors,
        show_frequency_legend,
        looping,
        has_a,
        has_b,
        playing,
        rate,
        variant,
    } = options;
    let (english, russian) = lines(text);
    let mut action = None;
    let width = (rect.width() - 16.0).max(1.0);
    let mut y = bottom;
    for (line, english_line) in [(&russian, false), (&english, true)] {
        if line.is_empty() || (!english_line && !dual && !english.is_empty()) {
            continue;
        }
        let font = FontId::proportional(if english_line { size } else { size * 0.87 });
        let color = if english_line {
            Color32::WHITE
        } else {
            Color32::from_gray(223)
        };
        let galley = if english_line && frequency_colors {
            ui.painter()
                .layout_job(super::frequency::layout(line, font, width))
        } else {
            ui.painter().layout(line.clone(), font, color, width)
        };
        let words = if english_line {
            cache.for_line(line)
        } else {
            &[]
        };
        y -= galley.size().y + 4.;
        let mut offset = 0;
        for row in &galley.rows {
            let left = rect.center().x - row.size.x / 2.;
            let top = y + row.pos.y;
            let origin = pos2(left - row.pos.x, y);
            let bounds = Rect::from_min_size(pos2(left, top), row.size);
            let painter = ui.painter().with_clip_rect(bounds);
            ui.painter().rect_filled(
                bounds.expand2(vec2(4., 1.)),
                3.,
                Color32::from_black_alpha(210),
            );
            painter.galley(origin, galley.clone(), color);
            for token in words {
                let first = token.start.max(offset);
                let end = token.end.min(offset + row.glyphs.len());
                if first >= end {
                    continue;
                }
                let glyph = &row.glyphs[end - offset - 1];
                let area = Rect::from_min_max(
                    pos2(left + row.glyphs[first - offset].pos.x, top),
                    pos2(left + glyph.pos.x + glyph.advance_width, top + row.size.y),
                );
                let senses = token.lemma.and_then(|key| DICTIONARY.entries.get(key));
                if colors && let Some(entries) = senses {
                    let color = if token.lemma.unwrap().contains(' ') {
                        Some(EXPRESSION_COLOR)
                    } else {
                        part_color(&entries[token.sense].pos)
                    };
                    if let Some(color) = color {
                        let thickness = (area.height() * 0.12).clamp(3., 5.);
                        painter.hline(
                            area.x_range(),
                            area.bottom() - thickness / 2.,
                            Stroke::new(thickness, color),
                        );
                    }
                }
                let response = ui.interact(
                    area,
                    ui.scope_id().with(("study-word", offset, first)),
                    Sense::click(),
                );
                if let (Some(lemma), Some(entries)) = (token.lemma, senses)
                    && response.secondary_clicked()
                {
                    action = Some(Action::Save(
                        lemma.into(),
                        entries[token.sense].translation.to_string(),
                        english.clone(),
                    ));
                }
                if response.hovered() {
                    egui::Tooltip::for_widget(&response).show(|ui| {
                        word_card(ui, token, senses.map(Vec::as_slice), &english);
                    });
                }
            }
            offset += row.glyphs.len();
        }
    }
    let rate_label = format!("{rate}×");
    let controls = [
        (
            "‹",
            "Previous subtitle",
            Action::Playback(Command::Previous),
            false,
        ),
        (
            "↻",
            "Loop this subtitle",
            Action::Playback(Command::CueLoop),
            looping,
        ),
        ("›", "Next subtitle", Action::Playback(Command::Next), false),
        (
            "A",
            if has_a {
                "Remove A"
            } else {
                "Set A at the start of this subtitle"
            },
            Action::Playback(Command::CueStart),
            has_a,
        ),
        (
            "",
            if playing { "Pause playback" } else { "Play" },
            Action::Playback(Command::PlayPause),
            false,
        ),
        (
            "B",
            if has_b {
                "Remove B"
            } else {
                "Set B at the end of this subtitle"
            },
            Action::Playback(Command::CueEnd),
            has_b,
        ),
        (
            "×",
            "Clear A–B repeat",
            Action::Playback(Command::Reset),
            false,
        ),
        (
            "−",
            "Slower by 0.1×",
            Action::Speed(((rate * 100.).round() - 10.).max(25.) / 100.),
            false,
        ),
        (
            rate_label.as_str(),
            "Reset playback speed to 1×",
            Action::Speed(1.),
            false,
        ),
        (
            "+",
            "Faster by 0.1×",
            Action::Speed(((rate * 100.).round() + 10.).min(200.) / 100.),
            false,
        ),
    ];
    let gap = 2.;
    let rate_width = 48.;
    let variant_width = if variant.is_some() || text.is_empty() {
        68.
    } else {
        0.
    };
    let compact_buttons = (controls.len() - 1) as f32;
    let button_width = ((rect.width() - 8. - rate_width - variant_width - compact_buttons * gap)
        / compact_buttons)
        .clamp(10., 26.);
    let total_width = compact_buttons * (button_width + gap) + rate_width + variant_width;
    let mut left = rect.center().x - total_width / 2.;
    if frequency_colors && show_frequency_legend {
        y = super::frequency::paint_legend(ui, rect, y - 2.);
    }
    let panel_y = (y - 28.).max(rect.top());
    for (label, hint, selection, on) in controls {
        let width = if label == rate_label {
            rate_width
        } else {
            button_width
        };
        let area = Rect::from_min_size(pos2(left, panel_y), vec2(width, 23.));
        left += width + gap;
        let enabled = match selection {
            Action::Playback(Command::Reset) => has_a || has_b,
            Action::Playback(Command::CueStart) => has_a || !text.is_empty(),
            Action::Playback(Command::CueEnd) => has_b || !text.is_empty(),
            _ => true,
        };
        let response = ui.interact(
            area,
            ui.scope_id().with(("study-action", label)),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        ui.painter()
            .rect_filled(area, 3., Color32::from_black_alpha(210));
        let ink = if !enabled {
            Color32::GRAY
        } else if on {
            Color32::LIGHT_BLUE
        } else {
            Color32::WHITE
        };
        let icon = match selection {
            Action::Playback(Command::CueLoop) => Some(super::controls::Icon::Replay),
            Action::Playback(Command::PlayPause) => Some(if playing {
                super::controls::Icon::Pause
            } else {
                super::controls::Icon::Play
            }),
            _ => None,
        };
        if let Some(icon) = icon {
            super::controls::draw_scaled(ui.painter(), area.center(), icon, ink, 0.72);
        } else {
            ui.painter().text(
                area.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(16.),
                ink,
            );
        }
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, hint));
        if response.on_hover_text(hint).clicked() {
            action = Some(selection);
        }
    }
    if let Some((label, engine)) = variant {
        let area = Rect::from_min_size(pos2(left, panel_y), vec2(variant_width - gap, 23.));
        let response = ui.interact(
            area,
            ui.scope_id().with("subtitle-model-switch"),
            Sense::click(),
        );
        let color = match engine {
            Some(super::subtitle_translation::Engine::Mozilla) => Color32::from_rgb(27, 88, 99),
            Some(super::subtitle_translation::Engine::HyMt) => Color32::from_rgb(100, 61, 129),
            None => Color32::from_gray(52),
        };
        ui.painter().rect_filled(area, 3., color);
        ui.painter().text(
            area.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(13.),
            Color32::WHITE,
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                "Switch translation for this subtitle",
            )
        });
        if response
            .on_hover_text("Switch translation for this subtitle · Mozilla / Hy-MT")
            .clicked()
        {
            action = Some(Action::ToggleTranslation);
        }
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_words_find_translations_for_forms_and_expressions() {
        assert!(!word_meanings("  Voice  ").is_empty());
        assert_eq!(word_meanings("went"), word_meanings("go"));
        assert_eq!(word_meanings("take   off"), word_meanings("take off"));
        assert!(word_meanings("xqzzt").is_empty());
        let (meaning, _) = word_meanings("voice")[0];
        assert!(pronunciation("voice", meaning).is_some());
    }

    #[test]
    fn saved_word_headings_fit_wide_and_narrow_panels() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        fonts.families.insert(
            egui::FontFamily::Name("Study phonetics".into()),
            fonts.families[&egui::FontFamily::Proportional].clone(),
        );
        ctx.set_fonts(fonts);
        for (width, word, compact) in [
            (600., "voice", false),
            (100., "voice", true),
            (140., "take off", true),
        ] {
            let mut output = ctx.run_ui(egui::RawInput::default(), |root| {
                root.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(Rect::from_min_size(pos2(0., 0.), vec2(width, 100.))),
                    |ui| {
                        let left = ui.cursor().left();
                        saved_word_heading(ui, word, "");
                        assert!(
                            ui.min_rect().right() <= left + width + 1.,
                            "width={width} left={left} rect={:?}",
                            ui.min_rect()
                        );
                    },
                );
            });
            output.textures_delta.clear();
            let text = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let heading = text
                .iter()
                .find(|text| text.galley.job.text == word)
                .unwrap();
            assert_eq!(heading.pos.x, 0., "Saved words must start at the left edge");
            for (range, band) in super::super::frequency::words(word) {
                let section = heading
                    .galley
                    .job
                    .sections
                    .iter()
                    .find(|section| (section.byte_range.start.0..section.byte_range.end.0) == range)
                    .unwrap();
                assert_eq!(
                    section.format.underline.color,
                    super::super::frequency::BANDS[band].1
                );
                assert_eq!(section.format.underline.width, 2.);
            }
            assert!(!text.iter().any(|text| text.galley.job.text.contains('ⓘ')));
            assert_eq!(
                output
                    .shapes
                    .iter()
                    .any(|shape| matches!(shape.shape, egui::Shape::Circle(_))),
                compact
            );
            let reading = text.iter().find(|text| text.galley.job.text.contains('/'));
            assert_eq!(reading.is_some(), !compact);
            if let Some(reading) = reading {
                assert!(reading.pos.x >= heading.pos.x + heading.galley.size().x);
                assert!(reading.pos.x + reading.galley.size().x <= width - 24.);
            }
            output.textures_delta.clear();
        }
    }

    #[test]
    fn saved_word_delete_button_reports_click_even_without_pronunciation() {
        let ctx = egui::Context::default();
        let point = pos2(188., 13.);
        let mut clicked = false;
        for pressed in [None, Some(true), Some(false)] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::PointerMoved(point));
            if let Some(pressed) = pressed {
                input.events.push(egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut output = ctx.run_ui(input, |root| {
                root.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(Rect::from_min_size(pos2(0., 0.), vec2(200., 100.))),
                    |ui| {
                        clicked = saved_word_heading(ui, "xqzzt", "");
                    },
                );
            });
            output.textures_delta.clear();
            assert_eq!(clicked, pressed == Some(false));
        }
    }

    #[test]
    fn cards_use_ipa_for_the_spoken_form_and_part_of_speech() {
        assert_eq!(
            DICTIONARY.pronunciation("Voice", "noun").as_deref(),
            Some("/vɔɪs/ · войс")
        );
        assert_ne!(
            DICTIONARY.pronunciation("went", "verb"),
            DICTIONARY.pronunciation("go", "verb")
        );
        assert!(DICTIONARY.pronunciation("went", "verb").is_some());
        assert_ne!(
            DICTIONARY.pronunciation("close", "verb"),
            DICTIONARY.pronunciation("close", "adjective")
        );
    }

    #[test]
    fn bilingual_cues_join_wrapped_lines_by_language() {
        assert_eq!(
            lines("Мы скоро\nвзлетаем.\nWe take off\nsoon."),
            ("We take off soon.".into(), "Мы скоро взлетаем.".into())
        );
    }

    #[test]
    fn cards_use_longest_phrases_irregular_forms_and_context() {
        let words = tokens("We took off. They run. A run!");
        let phrase = &words[1];
        assert_eq!(phrase.lemma, Some("take off"));
        assert_eq!((phrase.start, phrase.end), (3, 11));
        let senses = &DICTIONARY.entries["run"];
        assert_eq!(senses[words[3].sense].pos.as_ref(), "verb");
        assert_eq!(senses[words[5].sense].pos.as_ref(), "noun");
        // Examples are authored pairs with a translation.
        let hello = &DICTIONARY.entries["hello"][0];
        let pairs = super::super::dictionary::examples("hello", &hello.pos, &hello.translation);
        assert!(
            pairs
                .iter()
                .any(|(en, ru)| en.contains("ello") && !ru.is_empty())
        );
        assert!(
            DICTIONARY
                .pronunciation("hello", "")
                .unwrap()
                .contains(" · ")
        );
        assert!(tokens("Xqzzt")[0].lemma.is_none());
    }
}

#[test]
fn bilingual_names() {
    assert_eq!(
        lines("Our new CEO from New York.\nЭто CEO из New York."),
        (
            "Our new CEO from New York.".into(),
            "Это CEO из New York.".into()
        )
    );
}
