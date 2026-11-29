use std::{collections::HashMap, sync::LazyLock};

use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};

use super::learning::Command;

#[derive(Clone, Copy)]
struct SenseEntry {
    pos: &'static str,
    translation: &'static str,
    example: &'static str,
}

struct Dictionary {
    entries: HashMap<&'static str, Vec<SenseEntry>>,
    forms: HashMap<&'static str, &'static str>,
}

static DICTIONARY: LazyLock<Dictionary> = LazyLock::new(|| {
    let mut entries = HashMap::<_, Vec<_>>::new();
    let mut forms = HashMap::new();
    for line in include_str!("../../assets/study.tsv").lines() {
        let mut fields = line.split('\t');
        let (Some(word), Some(pos), Some(translation), Some(example)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if pos == "=" {
            forms.insert(word, translation);
        } else {
            entries.entry(word).or_default().push(SenseEntry {
                pos,
                translation,
                example,
            });
        }
    }
    Dictionary { entries, forms }
});

pub fn warm_dictionary() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        std::thread::spawn(|| LazyLock::force(&DICTIONARY));
    });
}

impl Dictionary {
    fn lookup(&self, word: &str) -> Option<&'static str> {
        let exact = |key: &str| self.entries.get_key_value(key).map(|(&lemma, _)| lemma);
        if let Some(lemma) = self.forms.get(word).copied().or_else(|| exact(word)) {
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
            .and_then(|senses| senses.iter().position(|entry| entry.pos == preferred))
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

pub enum Action {
    Playback(Command),
    Speed(f64),
    ToggleTranslation,
    Save(String, String, String),
}

pub fn paint(
    cache: &mut CaptionWords,
    ui: &egui::Ui,
    rect: Rect,
    bottom: f32,
    size: f32,
    text: &str,
    dual: bool,
    colors: bool,
    looping: bool,
    has_a: bool,
    ab: bool,
    rate: f64,
    variant: Option<(&str, Option<super::subtitle_translation::Engine>)>,
) -> Option<Action> {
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
        let galley = ui.painter().layout(line.clone(), font, color, width);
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
                        Some(Color32::from_rgb(216, 151, 255))
                    } else {
                        match entries[token.sense].pos {
                            "noun" | "proper noun" => Some(Color32::from_rgb(64, 239, 118)),
                            "verb" => Some(Color32::from_rgb(255, 80, 83)),
                            "adjective" => Some(Color32::GOLD),
                            _ => None,
                        }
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
                if let (Some(lemma), Some(entries)) = (token.lemma, senses) {
                    if response.secondary_clicked() {
                        action = Some(Action::Save(
                            lemma.into(),
                            entries[token.sense].translation.into(),
                            english.clone(),
                        ));
                    }
                    if response.hovered() {
                        egui::Tooltip::for_widget(&response).show(|ui| {
                            ui.strong(lemma);
                            for entry in entries {
                                ui.label(format!("{} · {}", entry.pos, entry.translation));
                                if !entry.example.is_empty() {
                                    ui.label(egui::RichText::new(entry.example).italics());
                                }
                            }
                            ui.weak(&english);
                        });
                    }
                } else {
                    response.on_hover_text("No local dictionary entry");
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
            "Start repeat at the beginning of this subtitle",
            Action::Playback(Command::CueStart),
            has_a,
        ),
        (
            "B",
            if ab {
                "Clear A–B repeat"
            } else {
                "End repeat at the end of this subtitle"
            },
            Action::Playback(if ab { Command::Reset } else { Command::CueEnd }),
            ab,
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
    let variant_width = if variant.is_some() { 68. } else { 0. };
    let button_width =
        ((rect.width() - 8. - rate_width - variant_width - 7. * gap) / 7.).clamp(10., 26.);
    let total_width = 7. * (button_width + gap) + rate_width + variant_width;
    let mut left = rect.center().x - total_width / 2.;
    let panel_y = (y - 28.).max(rect.top());
    for (label, hint, selection, on) in controls {
        let width = if label == rate_label {
            rate_width
        } else {
            button_width
        };
        let area = Rect::from_min_size(pos2(left, panel_y), vec2(width, 23.));
        left += width + gap;
        let response = ui.interact(
            area,
            ui.scope_id().with(("study-action", hint)),
            Sense::click(),
        );
        ui.painter()
            .rect_filled(area, 3., Color32::from_black_alpha(210));
        let ink = if on {
            Color32::LIGHT_BLUE
        } else {
            Color32::WHITE
        };
        if matches!(selection, Action::Playback(Command::CueLoop)) {
            super::controls::draw_scaled(
                ui.painter(),
                area.center(),
                super::controls::Icon::Replay,
                ink,
                0.72,
            );
        } else {
            ui.painter().text(
                area.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(16.),
                ink,
            );
        }
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, hint));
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
        assert_eq!(senses[words[3].sense].pos, "verb");
        assert_eq!(senses[words[5].sense].pos, "noun");
        assert!(!DICTIONARY.entries["hello"][0].example.is_empty());
        assert!(tokens("Xqzzt")[0].lemma.is_none());
    }
}
