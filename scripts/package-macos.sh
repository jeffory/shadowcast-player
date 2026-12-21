#!/usr/bin/env bash
# Stage the macOS release: the binary plus the Homebrew FFmpeg dylibs it links
# (and every non-system library those pull in), so the download runs on Macs
# without Homebrew or with a different FFmpeg major version.
#
# Usage: scripts/package-macos.sh <built binary> <output dir>
# Needs: brew install ffmpeg dylibbundler
#
# Output layout:
#   shadowcast-player      binary, loads its libraries from @executable_path/lib/
#   lib/                   bundled dylibs (ad-hoc signed)
#   licenses/ffmpeg/       FFmpeg licence texts (the bundled build is GPL)
set -euo pipefail

if [ $# -ne 2 ]; then
  echo "usage: $0 <built binary> <output dir>" >&2
  exit 2
fi

BIN=$1
OUT=$2
BREW_PREFIX=$(brew --prefix)
FFMPEG_PREFIX=$(brew --prefix ffmpeg)

rm -rf "$OUT"
mkdir -p "$OUT"
cp "$BIN" "$OUT/shadowcast-player"
cd "$OUT"

# Copy each non-system dylib into ./lib, point every load command at
# @executable_path/lib/, and ad-hoc re-sign what changed (Apple Silicon will
# not load a binary whose load commands changed after signing). -s resolves
# @rpath references inside Homebrew libs. dylibbundler asks on stdin when it
# cannot find a library; answer "quit" so CI fails instead of looping.
dylibbundler -od -b -x ./shadowcast-player -d ./lib -p @executable_path/lib/ \
  -s "$BREW_PREFIX/lib" <<<quit

# Fail if anything still loads from outside the system or the bundle.
bad=0
for f in shadowcast-player lib/*.dylib; do
  while read -r dep; do
    case "$dep" in
      /System/* | /usr/lib/* | @executable_path/lib/*) ;;
      *)
        echo "::error::$f still links $dep"
        bad=1
        ;;
    esac
  done < <(otool -L "$f" | tail -n +2 | awk '{print $1}')
  codesign --verify --strict "$f" || {
    echo "::error::$f has an invalid code signature"
    bad=1
  }
done
[ "$bad" -eq 0 ]

# The bundled FFmpeg is built with --enable-gpl --enable-version3: ship its
# licence texts with it.
mkdir -p licenses/ffmpeg
cp "$FFMPEG_PREFIX"/LICENSE.md "$FFMPEG_PREFIX"/COPYING.* licenses/ffmpeg/

echo "Bundled libraries:"
ls -1 lib
du -sh lib
