#!/usr/bin/env bash
# Builds the small FFmpeg that is in the Windows download: only the audio parts that Acidburn
# uses, and LAME. Without --enable-gpl and --enable-nonfree, so it is under the LGPL.
#
# Usage: build-ffmpeg.sh windows|native <new folder>
#
# The folder gets the programs, their licences, and `source` with everything needed to build
# them again. The licence demands that the source is offered with every download.
set -euo pipefail

target=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
script=$(realpath "$0")

ffmpeg=ffmpeg-9.1
ffmpeg_url=https://ffmpeg.org/releases/$ffmpeg.tar.xz
ffmpeg_sha256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
lame=lame-3.100
lame_url=https://downloads.sourceforge.net/project/lame/lame/3.100/$lame.tar.gz
lame_sha256=ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out/source"
fetch() {
    curl -fsSL --retry 3 -o "$out/source/$2" "$1"
    echo "$3  $out/source/$2" | sha256sum --check
}
fetch "$ffmpeg_url" "$ffmpeg.tar.xz" "$ffmpeg_sha256"
fetch "$lame_url" "$lame.tar.gz" "$lame_sha256"
cp "$script" "$out/source/"
tar -xf "$out/source/$ffmpeg.tar.xz" -C "$work"
tar -xf "$out/source/$lame.tar.gz" -C "$work"

case $target in
    windows)
        host=x86_64-w64-mingw32
        lame_target=(--host=$host)
        ffmpeg_target=(--enable-cross-compile --cross-prefix=$host- --arch=x86_64
            --target-os=mingw32 --disable-pthreads --enable-w32threads)
        exe=.exe
        ;;
    native)
        lame_target=()
        ffmpeg_target=()
        exe=
        ;;
    *) echo "unknown target: $target" >&2; exit 1 ;;
esac

cd "$work/$lame"
# The old configure script and code do not know about newer compilers.
CFLAGS="-O2 -std=gnu99 -Wno-incompatible-pointer-types" ./configure "${lame_target[@]}" \
    --prefix="$work/lame" --disable-shared --enable-static --disable-frontend --disable-decoder
make -j"$(nproc)"
make install

cd "$work/$ffmpeg"
join() { local IFS=,; echo "$*"; }
decoders=(aac aac_latm alac flac mp1float mp2float mp3float opus vorbis speex
    adpcm_ima_wav adpcm_ms pcm_alaw pcm_f32le pcm_f64le pcm_mulaw pcm_s16le pcm_s24le
    pcm_s32le pcm_u8)
./configure "${ffmpeg_target[@]}" \
    --extra-cflags="-I$work/lame/include" --extra-ldflags="-L$work/lame/lib -static" \
    --disable-autodetect --disable-everything --disable-debug --disable-doc \
    --disable-ffplay --disable-network \
    --enable-libmp3lame \
    --enable-protocol=file,pipe \
    --enable-demuxer=aac,flac,mov,mp3,ogg,wav \
    --enable-parser=aac,aac_latm,flac,mpegaudio,opus,vorbis \
    --enable-decoder="$(join "${decoders[@]}")" \
    --enable-encoder=libmp3lame,pcm_f32le,pcm_s16le \
    --enable-muxer=mp3,null,pcm_f32le,pcm_s16le \
    --enable-filter=aformat,anull,aresample,atempo,concat
grep -q '^#define FFMPEG_LICENSE "LGPL version 2.1 or later"' config.h
make -j"$(nproc)" "ffmpeg$exe" "ffprobe$exe"

cp "ffmpeg$exe" "ffprobe$exe" "$out/"
cp COPYING.LGPLv2.1 "$out/FFmpeg-LICENSE.txt"
cp "$work/$lame/COPYING" "$out/LAME-LICENSE.txt"
