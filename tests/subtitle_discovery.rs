use std::fs;

use anyhow::Result;
use rivplayer::{
    engine::read_sidecar,
    source::{LocalFile, MediaSource},
};

#[test]
fn optimized_subtitles_survive_removal_of_the_original() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let video = directory.path().join("016-01.01.06.02-22.09.2024.mkv");
    let original = video.with_extension("srt");
    let optimized = video.with_extension("optimized.srt");
    fs::write(&original, "1\n00:00:01,000 --> 00:00:02,000\nOriginal\n")?;
    fs::write(&optimized, "1\n00:00:01,000 --> 00:00:03,000\nOptimized\n")?;
    let source = LocalFile(video);
    assert_eq!(source.sidecar(), Some(optimized.clone()));

    fs::remove_file(original)?;
    assert_eq!(source.sidecar(), Some(optimized.clone()));
    let cues = read_sidecar(&optimized)?;
    assert_eq!(cues[0].text, "Optimized");
    assert_eq!(cues[0].end, 3.0);
    Ok(())
}

#[test]
fn subtitle_fallback_matches_the_video_and_ignores_other_files() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let video = directory.path().join("016.mkv");
    for name in ["015.optimized.srt", "0160.optimized.srt", "016.notes.txt"] {
        fs::write(directory.path().join(name), "unrelated")?;
    }
    fs::create_dir(video.with_extension("directory.srt"))?;
    let source = LocalFile(video.clone());
    assert_eq!(source.sidecar(), None);

    for suffix in ["optimized-2.srt", "edited.srt", "ru.VTT", "1.srt"] {
        let subtitle = video.with_extension(suffix);
        fs::write(&subtitle, "subtitle")?;
        assert_eq!(source.sidecar(), Some(subtitle.clone()));
        fs::remove_file(subtitle)?;
    }
    Ok(())
}

#[test]
fn exact_subtitles_take_priority_and_fallback_order_is_stable() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let video = directory.path().join("video.mkv");
    let source = LocalFile(video.clone());
    fs::write(video.with_extension("ru.srt"), "subtitle")?;
    fs::write(video.with_extension("edited.srt"), "subtitle")?;
    let exact = video.with_extension("ass");
    fs::write(&exact, "subtitle")?;
    assert_eq!(source.sidecar(), Some(exact.clone()));
    fs::remove_file(exact)?;
    assert_eq!(source.sidecar(), Some(video.with_extension("edited.srt")));
    Ok(())
}

#[test]
fn newest_optimized_revision_takes_priority_over_original_and_other_copies() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let video = directory.path().join("video.mkv");
    let source = LocalFile(video.clone());
    for suffix in [
        "srt",
        "edited.srt",
        "optimized.srt",
        "optimized-2.srt",
        "optimized-10.srt",
        "optimized-backup.srt",
    ] {
        fs::write(video.with_extension(suffix), "subtitle")?;
    }
    let newest = video.with_extension("optimized-10.srt");
    assert_eq!(source.optimized_sidecar(), Some(newest.clone()));
    assert_eq!(source.sidecar(), Some(newest.clone()));
    fs::remove_file(newest)?;
    assert_eq!(
        source.sidecar(),
        Some(video.with_extension("optimized-2.srt"))
    );
    Ok(())
}
