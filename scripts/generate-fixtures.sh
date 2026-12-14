#!/usr/bin/env bash
# Rebuilds the synthetic media used by tests/offline_decode.rs. Needs FFmpeg
# with libx264. The results are committed; run this only to change them.
set -eu
cd "$(dirname "$0")/../tests/fixtures"
ffmpeg -v error -y -f lavfi -i testsrc2=size=96x64:rate=10 -f lavfi -i sine=frequency=440:sample_rate=44100 \
    -t 2 -c:v libx264 -threads 1 -pix_fmt yuv420p -g 10 -bf 0 -c:a aac -b:a 48k -movflags +faststart h264-aac.mp4
ffmpeg -v error -y -i h264-aac.mp4 -i embedded.srt -map 0:v -map 1:s -c copy embedded.mkv
