#!/bin/sh
# Copy the shared dictionary database from VocabularyTrainer (a sibling
# checkout): meanings, pronunciation with Russian readings, the frequency list
# and authored bilingual examples. The packed file is committed here, so
# RivPlayer builds without the other repository.
set -eu
cd "$(dirname "$0")/.."
trainer=${VOCABULARY_TRAINER:-../VocabularyTrainer}
python3 "$trainer/scripts/build-dictionary-db.py" assets/dictionary.sqlite3.gz
