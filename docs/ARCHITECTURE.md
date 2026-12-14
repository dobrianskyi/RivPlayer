# RivPlayer architecture

RivPlayer is one executable. The library crate (`src/lib.rs`) holds everything
that works without a window: sources, the playback engine and small shared
helpers. The binary (`src/main.rs`) adds the command line, the application log
and the egui interface.

```
src/source.rs, src/source/   files and demuxers
src/engine/                  decoding, timing, audio output, subtitles
src/worker.rs                named threads and cancellation
src/files.rs                 atomic file publication
src/ui/                      window, library, subtitles, language learning
src/inspect.rs               the --check report
src/logging.rs               the application log
vendor/                      patched or pinned dependencies
```

## Sources

`MediaSource` gives the engine a seekable reader and a demuxer. `LocalFile`
is the only implementation with storage behind it; `CachedSource` wraps a
source and keeps one idle, already indexed demuxer so that a seek does not
parse the container index again. `source/network.rs` reads SMB and KIO-FUSE
files in cached blocks. `source/fragmented.rs` and `source/mpeg1ps.rs` cover
fragmented MP4 and MPEG-1 system streams.

## Engine

`pipeline::decode` runs one decoding session from open to end of stream:

1. `select_tracks` picks the video and audio streams.
2. `probe_timeline` finds the origin and duration.
3. `Seek::position` moves the demuxer to the target, optionally landing on a
   nearby keyframe for fast manual seeks.
4. The packet loop decodes video and audio and emits `Event`s. `AudioTimeline`
   places audio packets; `AudioChunk` trims padding and pre-seek samples.

`Player` owns the sessions. Each session runs on the `media-decoder` thread
and hands frames to the UI through a bounded queue with a 48 MiB budget.
A–B loops and condensed playback start the next session early and switch at a
`PlaybackCut`, so the clock, the picture and the sound change together.

`Clock` is the single time base. The audio callback (`output.rs`) derives the
sample position from it on every buffer, so audio follows the clock rather
than the other way round. `Prepared` chunks carry channel routing computed on
the decoder thread; the callback resamples them with a windowed sinc kernel
that reads across chunk boundaries.

Video decoders live in `decode.rs` (OxideAV, MPEG, rav1d) and `vaapi.rs`.
With VA-API, `dma.rs` exports a surface as DMA-BUF layers and keeps a lease
on it until the renderer has finished sampling. Cropped surfaces are exported
whole; the shader samples the visible rectangle.

## Interface

`ui::App` holds four groups of state — `media`, `subtitles`, `study` and
`library` — plus window state. Its methods are spread over files by area:

| File | Area |
| --- | --- |
| `mod.rs` | frame loop, input routing, learning actions |
| `media_files.rs` | opening files, history, pickers, library startup |
| `chrome.rs` | title bar, control bar, keyboard and wheel |
| `menu.rs` | the settings menu: pages, rows and actions |
| `captions_view.rs` | subtitle painting and condensed playback |
| `video.rs`, `video/egl.rs` | OpenGL renderer, DMA-BUF import |
| `preview.rs`, `storyboard.rs` | seek previews and their cache |
| `library.rs`, `sidebar.rs`, `library_rows.rs` | SQLite library and its panel |
| `study.rs`, `dictionary.rs`, `frequency.rs` | word cards and frequency bands |
| `subtitle_*.rs`, `translation_*.rs`, `cue_variants.rs` | generation, optimization and translation |

`video.rs` owns the pixel-format rules (`pixel_layout`, `coefficients`,
`sample_range`). The shader and the CPU thumbnail converter in `preview.rs`
both use them, so a new format is added in one place.

## Threads

Every thread has a name; the log prints it.

| Thread | Started by | Priority |
| --- | --- | --- |
| `media-decoder` | `Player` | normal |
| audio callback | cpal | real-time, never blocks or logs to disk |
| `mpris` | `ui/mpris.rs` | normal |
| `audio-retire`, `sidecar-reader`, `file-picker`, `reveal-file` | `worker::foreground` | normal |
| `transcript`, `seek-preview`, `storyboard`, `cover-art`, `dictionary`, `subtitle-*`, `translation-checkpoint`, `application-log` | `worker::spawn` / `worker::detached` | nice 10, idle I/O |

A job that can be abandoned takes an `Arc<AtomicBool>` from
`worker::Cancellation`. Dropping the owner sets the flag, so closing a file or
the window cancels its jobs without extra code.

Shared state is locked with `lock().unwrap_or_else(PoisonError::into_inner)`:
a panic on one thread must not take the others down.

## Files beside the video

| File | Purpose | Written by |
| --- | --- | --- |
| `movie.srt`, `movie.1.srt` | generated subtitles | `subtitle_generation.rs` |
| `movie.optimized.srt`, `movie.edited.srt` | optimized and edited copies | `engine/captions.rs` |
| `movie.mozilla.en-ru.srt`, `movie.hy-mt.en-ru.srt` | translated tracks | `translation_checkpoint.rs` |
| `movie.mp4.translations.json` | phrase translations | `translation_files.rs` |
| `movie.mp4.translation-work/` | resumable translation progress | `translation_checkpoint.rs` |

`files.rs` stages each file beside its target and renames it into place.
Existing files are never overwritten: `files::revisions` yields the next free
name. The translation checkpoint appends one SRT block per cue and syncs every
32 cues; on restart a torn final block is cut off.

The library database is `$XDG_DATA_HOME/rivplayer/library.sqlite3`, the
dictionary is unpacked next to it, the preview cache is under
`$XDG_CACHE_HOME`, and the log is `$XDG_STATE_HOME/rivplayer/rivplayer.log`.

## Logging

Use the `log` macros. `logging.rs` writes to stderr and to the log file
through a bounded queue, so a log call never waits for the disk. The default
level is `info`; `--verbose` or `RIVPLAYER_LOG=debug` adds decoder and seek
details. Panics are logged before the default report. The file rotates once at
4 MiB.

## Vendored crates

| Crate | Why |
| --- | --- |
| `vendor/oxideav-vaapi` | presentation leases for exported surfaces |
| `vendor/oxideav-dts` | unreleased fix for DTS Core gain and scale-factor codebooks |
| `vendor/winit` | positioned Wayland file drops on the 0.30 API |

Each directory has a `RIVPLAYER.md` with the upstream commit. A build needs
crates.io only.

## Checks

`cargo test` needs no network, display or sound card. `tests/offline_decode.rs`
decodes the fixtures made by `scripts/generate-fixtures.sh`. The ignored tests
need the media fetched by `scripts/check-containers.sh` and
`scripts/check-codecs.sh` and an isolated ALSA device.

CI (`.github/workflows/ci.yml`) runs rustfmt, Clippy with warnings denied, the
tests, ShellCheck, the notices check, and builds without default features and
with only `vaapi`.

`scripts/notices.py` regenerates `docs/THIRD-PARTY-NOTICES.txt` from
`Cargo.lock`; packaging runs it, and CI fails when the file is stale.