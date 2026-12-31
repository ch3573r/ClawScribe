#!/usr/bin/env bash
# Run in a clean MSYS2 UCRT64 shell. The same script in the installed
# encoder-source.tar rebuilds from the included archives without a download.
set -euo pipefail
export LC_ALL=C
here=$(cd "$(dirname "$0")" && pwd)
build=$(mktemp -d)
cd "$build"
verify_encoder() {
    # FFmpeg 8.0.1 wraps the LGPL 2.1 name across lines, including on Windows.
    license=$(./ffmpeg.exe -hide_banner -L | tr -s '[:space:]' ' ')
    if [[ "$license" != *"GNU Lesser General Public License as published by the Free Software Foundation; either version 2.1 of the License"* ]]; then
        echo "Expected FFmpeg under LGPL 2.1 or later. Encoder license output: $license" >&2
        exit 1
    fi
    # Exercise the packaged audio codecs entirely through files.
    ./ffmpeg.exe -v error -f lavfi -i anullsrc=r=16000:cl=mono -t 1 -c:a aac test.m4a
    ./ffmpeg.exe -v error -i test.m4a -c:a libmp3lame test.mp3
    ./ffmpeg.exe -v error -i test.mp3 -f s16le test.pcm
    test -s test.pcm
    # Exercise Hosted Whisper's segment muxer on the encoder we actually ship,
    # even if the native suite ran on another runner with a development encoder.
    ./ffmpeg.exe -v error -i test.m4a -c:a libmp3lame -b:a 32k -f segment \
        -segment_time 0.6 -reset_timestamps 1 -segment_list parts.csv part-%03d.mp3
    test -s part-000.mp3
    test -s part-001.mp3
    awk -F, '
        NR == 1 { first = ($1 == "part-000.mp3" && $2 == 0 && $3 >= 0.6 && $3 < 0.7); boundary = $3 }
        NR == 2 { second = ($1 == "part-001.mp3" && $2 == boundary && $3 >= 1 && $3 < 1.3) }
        END { exit !(NR == 2 && first && second) }
    ' parts.csv
}
if [[ "${1:-}" == --verify-only ]]; then
    trap 'rm -f -- ffmpeg.exe test.m4a test.mp3 test.pcm parts.csv part-*.mp3; cd "$here"; rmdir "$build"' EXIT
    cp "$here/../src-tauri/binaries/ffmpeg-x86_64-pc-windows-msvc.exe" ffmpeg.exe
    verify_encoder
    exit 0
fi
mkdir source prefix
cp "$here/build-encoder.sh" source/
fetch() {
    local file="${1##*/}"
    if [[ -f "$here/$file" ]]; then
        cp "$here/$file" "source/$file"
    else
        curl --fail --proto '=https' --retry 3 "$1" -o "source/$file"
    fi
    echo "$2  source/$file" | sha256sum --check
    tar xf "source/$file"
}
fetch https://ffmpeg.org/releases/ffmpeg-8.0.1.tar.xz 05ee0b03119b45c0bdb4df654b96802e909e0a752f72e4fe3794f487229e5a41
fetch https://deb.debian.org/debian/pool/main/l/lame/lame_3.100.orig.tar.gz ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e
prefix=$(cygpath -m "$build/prefix")
jobs=$(nproc)
(
    cd lame-3.100
    CFLAGS="-O2 -std=gnu11" ./configure --prefix="$prefix" --disable-shared --enable-static --disable-frontend \
        --disable-decoder --disable-gtktest --disable-nasm
    make -j"$jobs" V=0
    make install
)
(
    cd ffmpeg-8.0.1
    ./configure --disable-autodetect --disable-network --disable-doc --disable-debug \
        --disable-ffplay --disable-ffprobe --disable-gpl --disable-nonfree \
        --disable-shared --enable-static --enable-libmp3lame \
        --extra-cflags="-I$prefix/include" --extra-ldflags="-L$prefix/lib -static"
    make -j"$jobs" ffmpeg.exe
)
cp ffmpeg-8.0.1/ffmpeg.exe ffmpeg.exe
verify_encoder
sha256sum ffmpeg.exe > source/encoder.sha256
pacman -Q > source/toolchain.txt
# Preserve the static runtime notices installed with this compiler.
cp -R /ucrt64/share/licenses source/toolchain-licenses
tar cf encoder-source.tar -C source .
if [[ -f "$here/ffmpeg-8.0.1.tar.xz" ]]; then
    cp ffmpeg.exe "$here/"
else
    mkdir -p "$here/../src-tauri/binaries"
    cp ffmpeg.exe "$here/../src-tauri/binaries/ffmpeg-x86_64-pc-windows-msvc.exe"
    cp encoder-source.tar "$here/../../licenses/"
fi
