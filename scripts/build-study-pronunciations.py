"""Build the offline IPA index from FreeDict TEI, study.tsv and Tatoeba CC0."""
import bz2
from collections import defaultdict
from difflib import SequenceMatcher
import unicodedata
import pathlib
import re
import subprocess
import sys
import xml.etree.ElementTree as ET

tei, study, corpus, output = map(pathlib.Path, sys.argv[1:])
token = re.compile(r"[a-z]+(?:['-][a-z]+)*")
words = {line.split("\t", 1)[0] for line in study.read_text().splitlines()}
words = {word for word in words if all(token.fullmatch(w) for w in word.split(" "))}
with bz2.open(corpus, "rt") as sentences:
    for row in sentences:
        _, language, sentence, *_ = row.split("\t")
        if language == "eng":
            words.update(token.findall(sentence.lower().replace("’", "'")))

variants = defaultdict(list)
parts = {"n": "noun", "pn": "proper noun", "v": "verb", "adj": "adjective", "adv": "adverb"}
for _, entry in ET.iterparse(tei):
    if not entry.tag.endswith("}entry"):
        continue
    word = entry.findtext("{*}form/{*}orth").lower()
    pos = entry.findtext("{*}gramGrp/{*}pos", "word")
    for element in entry.findall("{*}form/{*}pron"):
        ipa = (element.text or "").strip()
        if word in words and ipa.startswith("/") and ipa.endswith("/") and len(ipa) > 2:
            variants[word, parts.get(pos, pos)].append(ipa)
    entry.clear()

# Generate missing entries once at build time. Blank lines separate utterances.
generated = {}
missing = sorted(words)
for start in range(0, len(missing), 256):
    batch = missing[start:start + 256]
    result = subprocess.run(["espeak-ng", "-q", "--ipa", "-v", "en-gb", "--stdin"],
                            input="\n\n".join(batch) + "\n\n", text=True,
                            capture_output=True, check=True)
    for word, ipa in zip(batch, result.stdout.splitlines(), strict=True):
        if ipa.strip():
            generated[word] = "/" + ipa.strip() + "/"

def comparable(ipa):
    return re.sub(r"[/ˈˌː.͡]", "", ipa).replace("ɹ", "r").replace("æ", "a").replace("̩", "")


pronunciations = {}
by_pos = {}
for (word, pos), choices in variants.items():
    expected = comparable(generated.get(word, ""))
    ipa = max(choices, key=lambda choice: SequenceMatcher(None, comparable(choice), expected).ratio())
    by_pos[word, pos] = ipa
    pronunciations.setdefault(word, ipa)
pronunciations = generated | pronunciations

# Broad Russian reading hints. English sounds without a Russian equivalent
# keep their precise representation in the adjacent IPA field.
sounds = {
    "aɪ": "ай", "ɑɪ": "ай", "aʊ": "ау", "ɑʊ": "ау", "eɪ": "эй", "ɔɪ": "ой",
    "oʊ": "оу", "əʊ": "оу", "ɪə": "иэ", "ɛə": "эа", "eə": "эа", "ʊə": "уэ",
    "tʃ": "ч", "dʒ": "дж", "ju": "ью", "jʊ": "ью", "əl": "эл",
    "p": "п", "b": "б", "t": "т", "d": "д", "k": "к", "g": "г", "ɡ": "г",
    "f": "ф", "v": "в", "θ": "с", "ð": "з", "s": "с", "z": "з", "ʃ": "ш",
    "ʒ": "ж", "h": "х", "m": "м", "n": "н", "ŋ": "нг", "l": "л", "ɫ": "л",
    "r": "р", "ɹ": "р", "j": "й", "w": "у", "ʍ": "у", "i": "и", "ɪ": "и",
    "e": "э", "ɛ": "э", "æ": "э", "a": "а", "ɑ": "а", "ɒ": "о", "ɔ": "о",
    "o": "о", "ʊ": "у", "u": "у", "ʌ": "а", "ə": "э", "ɜ": "ё", "ɐ": "а",
    "ɚ": "эр", "ɝ": "ёр", "ɾ": "р", "ʉ": "у", "ɵ": "о", "ɘ": "э", "x": "х",
    "ɖ": "д", "ʈ": "т", "ɳ": "н", "ø": "ё", "ɨ": "ы", "ɲ": "нь", "y": "ю",
    "ᵊ": "э", "ɢ": "г", "c": "к", "ʴ": "р", "ɦ": "х", "ɬ": "л",
    "ʁ": "р", "ɤ": "ы", "ɕ": "щ", "ɣ": "г", "ɸ": "ф", "q": "к", "ç": "х",
    "ʲ": "ь", "ʎ": "ль", "ɯ": "ы", "ᵻ": "и", "ʔ": "", "(": "(", ")": ")", "-": "-", "‿": " ",
}
vowels = "аеёиоуыэюя"


def reading(ipa):
    result = []
    for word in ipa.split(",")[0].strip("/").split():
        plain = "".join(c for c in unicodedata.normalize("NFD", word)
                        if not unicodedata.combining(c) and c not in "ːˌ.ʰʳʱˀ˞")
        hint = []
        stress = False
        while plain:
            if plain.startswith("ˈ"):
                stress = True
                plain = plain[1:]
                continue
            phoneme = plain[:2] if plain[:2] in sounds else plain[0]
            if phoneme not in sounds:
                return ""
            value = sounds[phoneme]
            if not hint and phoneme in ("ju", "jʊ"):
                value = "ю"
            if stress and phoneme != "w" and any(v in vowels for v in value):
                value = re.sub(f"([{vowels}])", r"\1́", value, count=1)
                stress = False
            hint.append(value)
            plain = plain[len(phoneme):]
        text = "".join(hint).replace("нгг", "нг").replace("ё́", "ё")
        if sum(c in vowels for c in text) <= 1:
            text = text.replace("́", "")
        result.append(text)
    return " ".join(result)


with output.open("w") as out:
    for word, ipa in sorted(pronunciations.items()):
        print(word, "", ipa, reading(ipa), sep="\t", file=out)
    for (word, pos), ipa in sorted(by_pos.items()):
        if ipa != pronunciations[word]:
            print(word, pos, ipa, reading(ipa), sep="\t", file=out)
