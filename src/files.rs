//! Stage files beside their target so publication stays on one filesystem.
use anyhow::Result;
use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

/// A base directory of the XDG specification: `$var` when it is an absolute
/// path, otherwise `$HOME/fallback`.
pub fn xdg_dir(var: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(fallback)))
}

/// The directory holding `path`; the current directory for a bare file name.
pub fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// An unsynced temporary file with the final content.
pub fn stage(path: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let mut tmp = NamedTempFile::new_in(parent(path))?;
    tmp.write_all(bytes)?;
    Ok(tmp)
}
/// Atomically replaces a file that can be rebuilt. Readers see the old or the
/// new content; after a crash the old content may come back.
pub fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = stage(path, bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

/// Like `replace`, and the new name survives a crash.
pub fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    replace(path, bytes)?;
    File::open(parent(path))?.sync_all()?;
    Ok(())
}

/// Generated tracks use movie.srt, movie.1.srt; named tracks use
/// movie.engine.srt, movie.engine-2.srt. Always reserve via no-clobber.
pub fn revisions<'a>(video: &'a Path, suffix: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    (0u64..).map(move |n| {
        video.with_extension(match (suffix, n) {
            ("", 0) => "srt".to_owned(),
            ("", _) => format!("{n}.srt"),
            (_, 0) => format!("{suffix}.srt"),
            _ => format!("{suffix}-{}.srt", n + 1),
        })
    })
}

pub fn persist_revision(mut tmp: NamedTempFile, video: &Path, suffix: &str) -> Result<PathBuf> {
    for path in revisions(video, suffix) {
        match tmp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => tmp = e.file,
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!()
}
