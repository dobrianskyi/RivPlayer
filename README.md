# RivPlayer

RivPlayer is a native Linux video player written in Rust for local MP4, MKV, WebM, MOV, AVI, MPEG-TS, and more. Tested video codecs include H.264, H.265 (HEVC), AV1, VP8, and VP9.

## What's new for subtitles and language learning

- **Translate an English subtitle track into Russian.** Turn on **Language learning** and choose **Translate track locally · Mozilla**. Read the English line with its Russian translation underneath. Translated lines become available as the job progresses. RivPlayer saves progress beside the video so an interrupted translation can resume.
- **Generate subtitles from speech.** For a video without a subtitle track, open **CC → Generate subtitles…** and select an installed speech model. Choose English for English speech, Russian for Russian speech, or multilingual for a supported language. You can then translate a generated English track with Mozilla.
- **Compare two translations of one line.** Add Hy-MT to switch the current Russian line between Mozilla and Hy-MT above the subtitles. Moving to another line returns to Mozilla. Phrase translations are stored beside the video, and completed translated tracks are saved as SRT files.
- **Study words and replay dialogue.** Hover over an English word for its Russian meaning, part of speech, pronunciation with a Russian-letter reading and English–Russian examples. Right-click to save it with the sentence to **Words**. Color words by frequency, analyze the whole track, slow playback, or loop a line or an A–B range.

In the current source build, **Language learning → Frequency analyzer → Show frequency color legend** remembers the legend’s visibility for each video.

## Install on Arch Linux x86_64

Download [install-rivplayer.sh](https://github.com/dobrianskyi/RivPlayer/releases/latest/download/install-rivplayer.sh) and open a terminal in the download folder. Pick the row that matches what you want to do. Run the command as your regular user and restart RivPlayer after installation.

| What you want to do | Components the installer selects | Command |
|---|---|---|
| Play local media, read existing subtitles and look up words | Player with offline dictionary | `bash install-rivplayer.sh --core-only` |
| Also translate English subtitles into Russian | Player + Mozilla | `bash install-rivplayer.sh` |
| Generate subtitles from English speech and translate them into Russian | Player + Mozilla + Wavo + English model | `bash install-rivplayer.sh --model english` |
| Generate subtitles from Russian speech | Player + Mozilla + Wavo + Russian model | `bash install-rivplayer.sh --model russian` |
| Transcribe speech with the multilingual model | Player + Mozilla + Wavo + multilingual model | `bash install-rivplayer.sh --model multilingual` |
| Compare Mozilla and Hy-MT translations | Player + Mozilla + Hy-MT runtime and weights | `bash install-rivplayer.sh --model hy-mt` |
| Use all of the above | All eight packages | `bash install-rivplayer.sh --all` |

You can combine options, for example `bash install-rivplayer.sh --model english --model hy-mt`. The standard installation downloads about 111 MiB. The complete set downloads about 6.4 GiB. Downloads come from RivPlayer’s GitHub Releases. Run the same command again after a connection drop to resume. Compatible installed packages are skipped on update.

### Language learning in the player

**Bilingual subtitles and replay controls.** The Russian translation follows the English line. The toolbar lets you replay a phrase, mark an A–B passage and adjust playback speed.

![English and Russian subtitles with frequency colors, the legend and replay controls](docs/screenshots/language-learning.png)

**Offline word card.** Hovering over *powerful* shows its frequency band, IPA with a Russian-letter reading, its part of speech, Russian meanings and authored English–Russian examples.

![The dictionary card for powerful in the subtitle line](docs/screenshots/word-card.png)

**Frequency analysis.** The report counts English word occurrences across the subtitle track and shows each band’s share.

![Frequency analyzer showing counts and percentages for the talk](docs/screenshots/frequency-analysis.png)

The video in these screenshots is Julian Treasure’s talk [How to speak so that people want to listen (TED)](https://www.ted.com/talks/julian_treasure_how_to_speak_so_that_people_want_to_listen).

### Update only the player

For an existing split installation, run `bash install-rivplayer.sh --core-only` from the new release to update just the player. Your installed Mozilla, Wavo, Hy-MT and model packages keep working. A change to subtitles, controls or word cards does not require downloading the models again.

The first upgrade from the old all-in-one package is different. That package owns the model files, so pacman would remove them when replacing it with just the player. The installer migrates all components together once. If you already have the complete offline kit, use the offline command below to migrate from local files.

For local development, build the player and use `scripts/package-arch.sh --install` with a fresh `RIVPLAYER_PKGREL`. On a split installation this packages and installs only the player, including on systems that have never installed Mozilla. For releases, increment a component’s version and publish its package only when that component changes. A player-only release can reuse the existing release URLs for every engine and model.

### What's in the release assets?

- `rivplayer-…pkg.tar.zst` contains the Arch player and dictionary. The `portable-core` archive provides both for compatible Linux x86_64 systems.
- `rivplayer-mozilla-…` contains the translation engine **and** its English/Russian model.
- `rivplayer-wavo-…` is the speech recognition engine. Pair it with one or more `rivplayer-model-english`, `rivplayer-model-russian` or `rivplayer-model-multilingual` packages.
- `rivplayer-hy-mt-runtime-…` runs the alternative translator. Its weights are in five `rivplayer-model-hy-mt-….partNN` files. The installer verifies and joins them automatically.
- `SHA256SUMS` lists the file checksums. The model build script is for maintainers. End users get ready-to-install packages.

### Install without internet

On a connected Arch x86_64 machine, download the full set once. Allow about 12 GiB of free space while the installer assembles it.

```sh
bash install-rivplayer.sh --prepare ./rivplayer-kit --all
```

Copy the resulting folder to the offline machine. With the required Arch system libraries already installed, run:

```sh
bash ./rivplayer-kit/install-rivplayer.sh --offline ./rivplayer-kit
```


## Playback

**Built-in codecs.** RivPlayer compiles its container readers and software decoders directly into the executable. Play supported files without installing codec packs, FFmpeg, GStreamer, or libmpv. Optional VA-API decoding uses a compatible GPU and driver. Software decoding is available on the CPU.

RivPlayer already plays standalone audio files such as MP3 and FLAC. A dedicated music interface and support for more audio formats are planned.

## Interface

![RivPlayer with a clock overlay, captions, and a frame preview above the red timeline](docs/screenshots/playback.png)

The YouTube-inspired layout keeps the seek bar, volume, **CC**, settings, and fullscreen controls close at hand. Hover over the timeline to preview a frame and its timestamp. Click the timeline, scroll over the video, or use the arrow keys to seek. The folder button opens a file, and the arrow beside it opens the library.

![RivPlayer with playback history and library tabs beside the video](docs/screenshots/library.png)

- **History** shows recently opened files and their saved positions. Select an entry to pick up where you left off.
- **Playlist** keeps files in order and can play the next item automatically. Drag files or folders into the list, or choose **Add Files**. A dropped folder adds video and audio files from its subfolders too.
- **Favorites** keeps selected files within reach. Choose **Add to Favorites** from the context menu in the history or playlist.

![RivPlayer with an active subtitle line, timestamped dialogue, and a repositioned clock](docs/screenshots/subtitles.png)

Use **CC** to choose an embedded track or open a subtitle file. The **Subtitles** tab lists timestamped lines. Select a line to jump to it, use **Replay** to hear it again, or enable **Repeat line** to loop it. The current line is highlighted, and auto-scroll is optional.

The **Time** menu offers **Show clock** and **Time remaining**. Drag the time overlay or subtitles to move them within the video. Positions are saved per file, and double-clicking an overlay resets its position. The playback and library screenshots in this section use *Blue Hour*, a demo clip created for RivPlayer.

RivPlayer uses the system's OpenGL and ALSA libraries for graphics and sound, with native Wayland and X11 window backends. The file chooser can use XDG Desktop Portal. Hardware decoding uses libva when a compatible driver is available.

## Build from source

Building requires Rust 1.95 or newer, a system linker, pkg-config, and ALSA development headers. On x86-64, install NASM for the default AV1 decoder. Dependencies come from crates.io; the three patched or pinned crates are in [`vendor/`](vendor).

```sh
cargo build --release --locked
./target/release/rivplayer "/path/to/video.mp4"
```

The default build enables rav1d’s SIMD kernels for software AV1 decoding. To build without NASM on x86-64, use `--no-default-features --features vaapi`.

- `--software` forces software decoding.
- `--vaapi` requires hardware decoding. In automatic mode, playback falls back to software if VA-API fails.
- `--verbose` adds decoder and seek details to the application log.
- `--no-default-features` is a Cargo build option that excludes VA-API.

The log is printed to the terminal and saved to `$XDG_STATE_HOME/rivplayer/rivplayer.log` (`~/.local/state/rivplayer/rivplayer.log` by default). Set `RIVPLAYER_LOG` to `error`, `warn`, `info`, `debug` or `off` to choose the level.
### Build the Arch Linux package

```sh
cargo build --release --locked
./scripts/package-arch.sh --install
```

Packages go to `dist/arch/`. The default `--player` mode builds only the player. Use `--engines` for the three runtime packages or `--all` for a complete offline package set. `--install` preserves the legacy installation's components. `--portable-core` creates a small Linux archive; `--portable` builds a full archive locally. For a player-only release, publish the new player, portable core, installer, model helper and checksums. Keep each unchanged component's original release tag in the installer. Bump the individual pack version when its contents change.

## Playback and library

- Open a file from the command line, press `Ctrl+O`, or drag a file onto the window. Without an argument, RivPlayer reopens the most recent available video at the saved position, paused. Completed videos start from the beginning. Use `--seek 0` to open a file explicitly at the beginning.
- Press `Space` or `K` for play and pause. Use `J`, `L`, `←`, or `→` to seek. The `0`–`9` keys jump to a fraction of the video. During playback, manual seeks in indexed MKV and MP4 videos can land on a keyframe up to six seconds from the target for a faster response. Pause first for precise positioning. Subtitle jumps and loops stay precise. Press `F` for fullscreen and `Esc` to close a menu or leave fullscreen.
- The volume slider expands to offer up to 200% gain once it reaches 100%. Adjust volume with the slider, the wheel over the volume icon, or `↑` and `↓`. Use `M` to toggle mute and `C` to toggle subtitles.
- The settings menu offers pitch-preserving playback speeds from 0.25× to 2×. **Video track** appears when multiple video tracks are available. **Audio** selects an embedded track or loads an external audio file. The external selection is remembered per video. If the external file becomes unavailable, playback uses an embedded track. **Use original audio** restores the embedded track and clears the saved external selection.
- Enable **Loop video** directly under **Playback speed** in the gear menu to restart the current video when it ends. With looping off, a video opened from **Playlist** advances to the next item in the list, and a video opened from **History** stops at the end. RivPlayer remembers the setting.
- Videos fit inside the window while preserving their aspect ratio. The library opens to the right of the video. Its visibility, selected tab, and current playlist are saved.
- Reorder entries in **History**, **Playlist**, or **Favorites** by dragging the thumbnail or handle. Hover over an entry to see its full name and path. The context menu offers **Open in File Manager** and library actions. **Clear all history** and **Clear all playlist** clear entries from their lists.
- In **Playlist**, use **Open** to select a saved list, **Add Files** to add media to it, and **Create** to name a new playlist. Use **…** beside a custom playlist's name to rename or delete it. Dropping multiple files onto the video area also starts the first file.
- In **History**, use the list-plus button or right-click a video and choose **Add to Playlist** to append it to the current playlist.
- Right-click the video for **File → Open…**, **Settings**, and **File Information**. **Settings → Controls** configures single-click and double-click actions and the scroll-wheel seek step. The defaults are play/pause, fullscreen, and five seconds. **File Information** shows file details and the active decoder.
- Set **Settings → General → Hardware acceleration** to **Off** and restart RivPlayer to use the CPU for video decoding and Mesa software rendering. The setting is saved locally and applies to RivPlayer. The desktop compositor continues to manage the display.
- Press **I** to show playback statistics: codec and resolution, average decode time, displayed frames per second, skipped frames, video offset from the playback clock, startup/seek readiness time, video queue and audio device latency. Hardware playback also shows the DRM render node and whether DMA-BUF is active.
- **Settings → Display** selects Automatic, CPU, VA-API or Energy saving. Automatic considers codec, resolution, available CPU parallelism and direct rendering support. It favors software for 1080p AV1 on multicore machines. Energy saving prefers integrated graphics. Select a render node to override automatic device selection. Clear **Use DMA-BUF when available** to force conventional uploads. To keep hardware rendering with software decoding, leave **General → Hardware acceleration** on and select **CPU** under Display.
- Seek previews are generated in a background thread and cached. Play and pause display a short overlay. Pausing stops the playback clock and releases queued samples. Resuming synchronizes video and audio to the saved position.
- KDE media keys and the media widget use MPRIS for play, pause, seeking, and playlist navigation.
- If the audio output fails, RivPlayer retries the connection up to three times from the current position. Audio failures and reconnection attempts are written to the application log (`~/.local/state/rivplayer/rivplayer.log`).
- Local file drops work on X11 and native Wayland. Use `RIVPLAYER_WAYLAND=0` for X11 or `RIVPLAYER_WAYLAND=1` for Wayland.

History, playlists, favorites, and settings live in `$XDG_DATA_HOME/rivplayer/library.sqlite3`, with `~/.local/share/rivplayer/library.sqlite3` as the default. When upgrading from RVideoPlayer, RivPlayer automatically opens the existing database in the `rvideoplayer` directory if a new database has yet to be created.

## Subtitles and language learning

- **CC** stays available during playback. Use it to choose a track, open an external file, or toggle **Show on video**. Open the **Subtitles** tab in the library or press `Shift+C` to see the transcript. Embedded text cues are indexed in the background.
- With **CC → Auto-scroll** enabled, the transcript returns to the current playback position when you resume or seek.
- **CC → Condense** skips gaps longer than two seconds in the selected track. RivPlayer prepares the next subtitle's video and audio ahead of the jump. Short pauses play through normally. The setting is remembered globally and takes effect when the video has subtitles. Active line and A–B loops take priority.
- **CC → Optimize Subtitles** joins short fragments and absorbs standalone fillers into a neighboring cue's time span. The video overlay shows progress and clears shortly after completion. RivPlayer saves and selects an `.optimized.srt` copy beside the video. **CC → Restore Original Subtitles** returns to the previous track.
- **CC → Generate subtitles…** asks for the language of the selected audio track. **Russian** uses GigaAM v3, **English** uses Parakeet TDT v2, and **European Languages** uses Parakeet Ultra with automatic language detection. Progress appears where the subtitles are displayed. Use **CC → Cancel subtitle generation** to stop the task. RivPlayer saves and opens the SRT next to the video and keeps previous SRT versions under numbered filenames.
- Click **Translate subtitle** beside the captions on the video or hover over a transcript line to reveal its translation button. A click translates between English and Russian based on the line's text. Right-click the button to choose **Russian**, **English**, or **German**. English–Russian translations run locally with Mozilla Bergamot; German uses Hy-MT3. Models load on first use. Both engines close with the player, and Hy-MT can unload its model after five idle minutes. In **Settings → General → Translation**, choose **Disabled** to hide both translation buttons and unload the model immediately.
- Load external SRT, WebVTT, ASS/SSA, PGS (`.sup`), or VobSub (`.idx` with a matching `.sub`) from the menu or drop them onto the video. Files with the same base name as the video load automatically. ASS/SSA renders as plain text. The transcript lists timestamps for external bitmap subtitles.
- `Shift+←` and `Shift+→` move between lines. `Shift+↓` replays the active line. `Shift+↑` toggles its loop. Right-click any line and select **Repeat this line** to loop it.
- Use **A–B controls** in the gear menu to show or hide the timeline controls. Press `[` to set A and `]` to set B and start repeating. `Shift+L` toggles the range repeat, and `Shift+R` clears both points. Points are restored per file, with repeat re-enabled manually. The player prepares the next pass while the current one is playing.
- **Time → Show clock** displays the local time. **Time → Time remaining** counts down to the end of the current video and appears to the right of the clock when both are enabled. Set the overlay size in **Settings → General**. **Alarm** pauses the video and shows an in-player alert after 30, 45, 60, or 120 minutes, or a custom interval.
- **Voice Boost** in the **Audio** menu emphasizes an active center channel on surround tracks or boosts the speech range in the stereo center. Toggle it during playback.
- Playback settings are saved locally. Subtitle and audio tracks, playback position, A–B points, and overlay positions can be restored per file.

### Language learning

Open **Language learning** beside **CC** to enable study captions. With a text
track selected, **Translate track locally · Mozilla** creates a bilingual SRT
using the Mozilla pack. Its English–Russian models and JavaScript runtime run locally. **Translate track with Hy-MT…**
translates the entire track with the optional Hy-MT3 pack instead.

Each engine saves its own file beside the video (`video.mozilla.en-ru.srt` or
`video.hy-mt.en-ru.srt`). Progress is saved as each cue is translated. To resume after
restarting, choose the same source and engine. English appears above Russian
and long lines wrap to the available width. Both bilingual display and grammar
underlines are enabled by default. **Keep playback controls visible** is also
on by default in Language learning, so the subtitle position stays steady.
RivPlayer remembers whether Language learning is enabled separately for each video.

Hover over an English word or expression for its Russian meanings, part of
speech, IPA with a Russian-letter reading (/bɪɡ/ · биг) and English–Russian
examples. The bundled dictionary is the same SQLite database as VocabularyTrainer's
(FreeDict/WikDict meanings and authored example pairs; no Tatoeba); it is unpacked
once into `~/.local/share/rivplayer/` and refreshed with `scripts/update-dictionary.sh`.
The current subtitle is shown as context. Green marks nouns,
red verbs, gold adjectives and purple multiword entries. Right-click an entry
to save its translation and the subtitle in **Words**.

The colored model button above the subtitles switches the Russian line for the
current cue. Teal identifies Mozilla and purple identifies Hy-MT. A saved
alternative opens immediately. On first use the Russian line shows translation progress
until the requested engine returns its result. Click again to
restore the original version. Leaving the cue also restores the track’s translation
when you return. RivPlayer saves phrase translations beside the video in
`movie.mp4.translations.json`, grouped by engine and target language. Copy this
file with the video to keep individual translations. Completed tracks are ordinary
SRT files. Older library translations are copied into the video’s JSON on use.

The centered toolbar above the captions includes **−** and **+** for 0.1× speed
steps. Click the speed value to restore 1×. Use **‹** and **›** to move between cues, or **↻** to loop
one cue. Choose **A** on the first cue and **B** on the last to repeat the
whole passage immediately. Use the play/pause button between the marks to pause
or resume. Click a set mark to remove just that boundary and set it on another cue.
Click **×** after **B** to clear both marks and leave the loop.

Drop files or folders onto the open **Favorites** tab to add media. Folders
are scanned recursively, and existing favorites keep their order.

**Language learning → Frequency analyzer** colors English words by their rank in
the bundled OpenSubtitles 2018 learner list (shared with VocabularyTrainer). Word colors default to off for
each video. Select **Analyze all subtitles** for counts and percentages across
the English text of the selected track. Repeated words count each time.
The suggested learner level is a vocabulary-only heuristic based on the smallest
frequency range covering 95% of occurrences, with a minimum sample of 50 words.

## Tested containers and codecs

This table lists combinations exercised with actual media files. Support for a container depends on the codecs inside it.

| Container | Tested combinations |
| --- | --- |
| MP4 / M4A, including fragmented MP4 | H.264/AAC-LC, H.265 Main 10/AAC-LC, AV1/Opus, ALAC in M4A, and standalone AC-3 and E-AC-3 tracks in fMP4 |
| MKV / WebM | H.264 and VP8/DTS Core 5.1 in MKV, VP8/Vorbis, VP9/Opus, and AV1 in WebM |
| MOV | H.264, PCM, 24-bit ALAC, and six-channel ALAC |
| AVI | MPEG-4 Part 2 with MP3 or AC-3 |
| MPEG-TS / M2TS | H.264/AAC-LC and MPEG-2/MP2 |
| MPEG-1 System | MPEG-1/MP2 |
| MPEG-PS / VOB | MPEG-2/MP2 and MPEG-2/AC-3 |
| M4V | Variable-frame-rate H.264 |
| FLV | H.264/AAC-LC |
| Ogg / OGV | Theora/Vorbis |
| 3GP | H.264/AAC-LC |
| Standalone audio files | MP3, FLAC, AC-3, and E-AC-3 |

### Current limitations

RivPlayer targets local media without DRM. DTS-HD, TrueHD, WMA, WMV, VC-1, Sorenson Spark, embedded PGS/VobSub, and ASS/SSA styling and animation are outside the current support matrix. Seek thumbnails require a known duration. In unindexed MPEG-PS and FLV files, RivPlayer scans compressed packets for a keyframe and may need to decode from the start if it cannot find one.

For damaged MPEG-2, the decoder can use a reference frame to conceal an error. It can also skip a truncated AC-3 packet at the end of a file. The test suite exercises these paths with `TITLE01-ANGLE1.VOB`. Some Chromium samples have a green edge in the decoded chroma data. The repository documents the [sample sources](https://chromium.googlesource.com/chromium/src/%2Bshow/35bdfd670af4dff0df5aa6f27c5781affbc84070/media/test/data/README.md).

## Architecture

The [source layer](src/source.rs) gives the [playback engine](src/engine) random access to media. The engine handles demuxing, decoding, seeking, synchronization, audio, and frame queues. The [UI](src/ui) displays frames and converts YUV to RGB in OpenGL. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) describes the modules, threads, files written beside a video, logging and vendored crates.

The engine uses [OxideAV](https://github.com/OxideAV/oxideav-workspace), [rav1d](https://github.com/memorysafety/rav1d), [Symphonia](https://github.com/pdeljanov/Symphonia), and a [vendored VA-API adapter with presentation leases](vendor/oxideav-vaapi/RIVPLAYER.md). The decoded video queue has a 48 MiB budget per decoding session, with room for one larger frame when the queue is empty. The CPU plane pool retains at most 32 MiB. On compatible EGL drivers, VA-API surfaces are exported as DMA-BUF layers and sampled directly by OpenGL, including cropped H.264 and H.265 pictures. The decoder cannot overwrite a surface still being displayed. Unsupported layouts, incompatible GPUs or import failures revert to ordinary texture uploads. Ten-bit P010 frames keep their native plane layout. Audio is resampled to the device rate with a windowed sinc filter. Vulkan Video and a YouTube client are future work.

## Test

```sh
cargo test --locked
```

The default tests need no network, display or sound card. They decode small synthetic files in `tests/fixtures/`: H.264/AAC in MP4, an MKV with an embedded subtitle track and its SRT (rebuild them with `scripts/generate-fixtures.sh`), and `av1-opus.mkv`, generated with FFmpeg using `-f lavfi -i testsrc2=s=96x64:r=30:d=3 -f lavfi -i sine=d=3:r=48000 -ac 2 -c:a libopus -b:a 32k -c:v libsvtav1 -preset 10 -g 60 -crf 50`, which exercises AV1 backpressure and Opus trimming. GitHub Actions runs rustfmt, Clippy, the tests, ShellCheck and builds with and without VA-API on every push.

### Test with media files
```sh
./target/release/rivplayer --check --software video.mp4
./target/release/rivplayer --check --vaapi --seek 1.5 video.mp4
./scripts/check-media.sh
./scripts/check-media.sh --vaapi
./scripts/check-containers.sh
./scripts/check-codecs.sh
```

`--check` uses the same demuxers and decoders as the app and prints decoded frame and audio sample counts, presentation timestamps, and a luma checksum. The container suite tests variable frame rates, seeking, alternative tracks, subtitles, pause and resume, and malformed media. It also exercises subtitle navigation and A–B loops at different playback speeds using an isolated ALSA device. Samples come from [Chromium](https://chromium.googlesource.com/chromium/src/+/24db33777572825c8dc4e1fa37ece2affaa7636d/media/test/data/), the [Chromium archive](https://android.googlesource.com/platform/external/chromium_org/+/21a33e9/media/test/data/), and [kodewright/dummy-data](https://github.com/kodewright/dummy-data/tree/ab8818629d31995c4de5b10460609b5c8d7baa94/videos).

The codec suite checks timestamps and PCM after seeks, audio/video synchronization, damaged VOB playback, DTS Core against reference PCM, and bitmap subtitles. It uses public samples from the [FFmpeg sample archive](https://samples.ffmpeg.org/), the [FATE suite](https://fate-suite.ffmpeg.org/), and [libbitsub-core](https://github.com/altqx/libbitsub/tree/73c7e795808c35f4e63965e5351228d7437627f6/crates/core/src/testfiles).

Dependency licenses and source links are in the [third-party notices](docs/THIRD-PARTY-NOTICES.txt), generated from `Cargo.lock` by `scripts/notices.py`.
