"""Build assets/study.tsv from extracted FreeDict eng-rus TEI and WordNet 3.0."""
import bz2
import collections
import pathlib
import re
import sys
import xml.etree.ElementTree as ET

tei, wordnet, tatoeba, output = map(pathlib.Path, sys.argv[1:])
examples = {}
forms = {}
for part in ("noun", "verb", "adj", "adv"):
    for line in (wordnet / (part + ".exc")).read_text().splitlines():
        form, lemma, *_ = line.split()
        forms.setdefault(form, lemma)
    for line in (wordnet / ("data." + part)).read_text().splitlines():
        if not line[:1].isdigit():
            continue
        data, gloss = line.split("|", 1)
        fields = data.split()
        for word in fields[4:4 + 2 * int(fields[3], 16):2]:
            word = word.replace("_", " ").lower()
            for example in re.findall(r'"([^"]+)"', gloss):
                if re.search(r"\b" + re.escape(word) + r"\b", example, re.I):
                    examples.setdefault((word, part), example)
                    break

entries = collections.defaultdict(lambda: collections.defaultdict(list))
for _, entry in ET.iterparse(tei):
    if not entry.tag.endswith("}entry"):
        continue
    key = entry.findtext("{*}form/{*}orth").lower()
    pos = entry.findtext("{*}gramGrp/{*}pos", "word")
    pos = {"n": "noun", "pn": "proper noun", "v": "verb", "adj": "adjective",
           "adv": "adverb"}.get(pos, pos)
    for quote in entry.findall(".//{*}cit[@type='trans']/{*}quote"):
        value = " ".join("".join(quote.itertext()).split()).replace("[[", "").replace("]]", "")
        if value and value not in entries[key][pos]:
            entries[key][pos].append(value)
    entry.clear()

# Only the Tatoeba CC0 export is accepted here, not the general CC BY corpus.
usage = {}
with bz2.open(tatoeba, "rt") as corpus:
    for row in corpus:
        _, lang, sentence, *_ = row.rstrip("\n").split("\t")
        words = sentence.lower().split()
        if lang != "eng" or not 4 <= len(words) <= 14:
            continue
        words = [w.strip(".,!?:;\"") for w in words]
        for start in range(len(words)):
            for length in range(1, min(6, len(words)-start)+1):
                key = " ".join(words[start:start+length])
                if key in entries:
                    usage.setdefault(key, sentence)

with output.open("w") as out:
    for key, senses in sorted(entries.items()):
        if not key or not key.isascii():
            continue
        for pos, meanings in senses.items():
            example = examples.get((key, {"adjective": "adj", "adverb": "adv"}.get(pos, pos)), "")
            print(key, pos, ", ".join(meanings[:5]), example or usage.get(key, ""), sep="\t", file=out)
    for form, lemma in sorted(forms.items()):
        if lemma in entries and form != lemma and lemma.isascii():
            print(form, "=", lemma, "", sep="\t", file=out)
