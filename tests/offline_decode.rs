//! Rebuild with scripts/generate-fixtures.sh. No display, sound card or network.
use rivplayer::{
    engine::{self, DecodeMode, Event, Options},
    source::LocalFile,
};
use std::{path::PathBuf, sync::atomic::AtomicBool};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn software_decode_and_seek() -> anyhow::Result<()> {
    for pos in [0., 1.3] {
        let mut frames = vec![];
        let mut audio = vec![];
        engine::run(
            &LocalFile(fixture("h264-aac.mp4")),
            Options {
                position: pos,
                mode: DecodeMode::Software,
                ..Default::default()
            },
            &AtomicBool::new(false),
            |event| {
                match event {
                    Event::Video(frame) => {
                        assert_eq!((frame.picture.width, frame.picture.height), (96, 64));
                        frames.push(frame.time);
                    }
                    Event::Audio(chunk) => {
                        assert_eq!(chunk.samples.rate, 44100);
                        if chunk.samples.data.iter().any(|s| s.abs() > 0.01) {
                            audio.push(chunk.time);
                        }
                    }
                    _ => {}
                }
                true
            },
        )?;
        assert!(
            (frames[0] - pos).abs() < 0.101 && frames.last().unwrap() > &1.8,
            "{frames:?}"
        );
        assert!(
            (audio[0] - pos).abs() < 0.05 && audio.last().unwrap() > &1.8,
            "{audio:?}"
        );
    }
    Ok(())
}
#[test]
fn matroska_subtitles_match_sidecar() -> anyhow::Result<()> {
    let expected = engine::read_sidecar(&fixture("embedded.srt"))?;
    let mut embedded = vec![];
    engine::run(
        &LocalFile(fixture("embedded.mkv")),
        Options {
            mode: DecodeMode::Software,
            ..Default::default()
        },
        &AtomicBool::new(false),
        |event| {
            if let Event::Caption(_, cue) = event {
                embedded.push(cue);
            }
            true
        },
    )?;
    assert_eq!(expected.len(), 2);
    assert_eq!(embedded.len(), expected.len());
    for (cue, reference) in embedded.iter().zip(expected) {
        assert_eq!(cue.text, reference.text);
        assert!(
            (cue.start - reference.start).abs() < 0.001 && (cue.end - reference.end).abs() < 0.001
        );
    }
    Ok(())
}
