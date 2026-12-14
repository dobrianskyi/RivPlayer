//! The read-only dictionary database shared with VocabularyTrainer
//! (assets/dictionary.sqlite3.gz, see scripts/update-dictionary.sh): FreeDict
//! meanings, pronunciation with Russian-letter readings, the learner
//! frequency list and authored bilingual examples. It is unpacked once per
//! version into the data folder and opened read-only.
use std::{
    collections::HashMap,
    io::Read,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};

static PACKED: &[u8] = include_bytes!("../../assets/dictionary.sqlite3.gz");
const VERSION: &str = include_str!("../../assets/dictionary.sqlite3.gz.version");

fn unpack() -> Result<Vec<u8>> {
    let mut data = Vec::new();
    flate2::read::GzDecoder::new(PACKED).read_to_end(&mut data)?;
    Ok(data)
}

fn folder() -> Result<PathBuf> {
    Ok(super::data_home()?.join("rivplayer"))
}

/// A new read-only connection. Unit tests keep the dictionary in memory.
pub fn open() -> Result<Connection> {
    if cfg!(test) {
        let mut db = Connection::open_in_memory()?;
        static BYTES: LazyLock<Vec<u8>> = LazyLock::new(|| unpack().expect("dictionary"));
        db.deserialize_bytes(rusqlite::MAIN_DB, &BYTES)?;
        return Ok(db);
    }
    let dir = folder()?;
    let path = dir.join(format!("dictionary-{}.sqlite3", VERSION.trim()));
    if !path.is_file() {
        std::fs::create_dir_all(&dir)?;
        let partial = path.with_extension("partial");
        std::fs::write(&partial, unpack()?).context("Cannot unpack the dictionary")?;
        std::fs::rename(&partial, &path)?;
        // Older versions are no longer used.
        for entry in std::fs::read_dir(&dir)?.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("dictionary-") && entry.path() != path {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?)
}

/// One connection for lookups made while drawing (examples of a hovered word).
pub fn shared() -> std::sync::MutexGuard<'static, Connection> {
    static DB: LazyLock<Mutex<Connection>> =
        LazyLock::new(|| Mutex::new(open().expect("dictionary database")));
    DB.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Every row of a query as owned strings, kept for the whole run.
pub fn rows<const N: usize>(sql: &str) -> Vec<[Arc<str>; N]> {
    interned_rows(&mut Default::default(), sql)
}
pub fn interned_rows<const N: usize>(
    intern: &mut std::collections::HashSet<Arc<str>>,
    sql: &str,
) -> Vec<[Arc<str>; N]> {
    let db = shared();
    let mut stmt = db.prepare(sql).expect("dictionary query");
    stmt.query_map([], |row| {
        let mut fields = Vec::with_capacity(N);
        for i in 0..N {
            let value = row.get::<_, String>(i)?;
            let field = if let Some(known) = intern.get(value.as_str()) {
                Arc::clone(known)
            } else {
                let text: Arc<str> = value.into();
                intern.insert(text.clone());
                text
            };
            fields.push(field);
        }
        Ok(fields.try_into().unwrap())
    })
    .expect("dictionary query")
    .collect::<rusqlite::Result<_>>()
    .expect("dictionary row")
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .replace('ё', "е")
        .replace('\u{301}', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Up to two authored English–Russian pairs for one sense, the same choice
/// as VocabularyTrainer's word cards: the part of speech must agree and the
/// meanings must share a comma-separated item.
pub fn examples(word: &str, pos: &str, meaning: &str) -> Vec<(String, String)> {
    type Key = (String, String, String);
    type Pairs = Vec<(String, String)>;
    static CACHE: LazyLock<Mutex<HashMap<Key, Pairs>>> = LazyLock::new(Default::default);
    let key = (word.to_owned(), pos.to_owned(), meaning.to_owned());
    if let Some(found) = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return found.clone();
    }
    let items = |text: &str| {
        text.split([',', ';'])
            .map(normalize)
            .filter(|item| !item.is_empty())
            .collect::<Vec<_>>()
    };
    let wanted = items(meaning);
    let db = shared();
    let found = db
        .prepare_cached(
            "SELECT pos,meaning,en,ru FROM examples WHERE word=?1 COLLATE NOCASE AND source<>1
             ORDER BY source,id",
        )
        .and_then(|mut stmt| {
            stmt.query_map([word], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|(p, m, _, _)| {
            (p.is_empty() || p == pos) && items(m).iter().any(|item| wanted.contains(item))
        })
        .map(|(_, _, en, ru)| (en, ru))
        .take(2)
        .collect::<Vec<_>>();
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= 512 {
        cache.clear();
    }
    cache.insert(key, found.clone());
    found
}

#[test]
fn dictionary_has_meanings_readings_and_authored_examples() {
    let [meaning] =
        &rows::<1>("SELECT meaning FROM senses WHERE word='big' AND pos='adjective'")[0];
    let [ru] = &rows::<1>("SELECT ru FROM pronunciation WHERE word='hello'")[0];
    assert!(!ru.is_empty());
    let pairs = examples("big", "adjective", meaning);
    assert!(
        !pairs.is_empty()
            && pairs
                .iter()
                .all(|(en, ru)| !en.is_empty() && !ru.is_empty())
    );
}
