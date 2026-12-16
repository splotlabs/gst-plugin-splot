#!/usr/bin/env bash
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>
#
# Installs the plugin in an empty directory, loads it with an empty registry and runs the
# pipelines of README.md. Windows needs the Bash of Git.
# Usage: scripts/check-installed.sh <directory with the library> [validator]
# With `validator`, the library must have the validator. Without it, the script looks for it.
set -euo pipefail

directory="$(cd "${1:?usage: check-installed.sh <directory> [validator]}" && pwd)"
cd "$(dirname "$0")/.."
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
# gst-launch on Windows needs forward slashes.
command -v cygpath > /dev/null && work="$(cygpath -m "$work")"
mkdir "$work/plugins"
for library in libgstsplot.so libgstsplot.dylib gstsplot.dll; do
    if [ -f "$directory/$library" ]; then cp "$directory/$library" "$work/plugins"; fi
done
# GStreamer prefers the names with the suffix.
export GST_PLUGIN_PATH_1_0="$work/plugins" GST_REGISTRY_1_0="$work/registry.bin"

limited() {
    # macOS has no `timeout`.
    perl -e 'alarm shift; exec @ARGV or die "$ARGV[0]: $!\n"' 300 "$@"
}
inspect() {
    limited gst-inspect-1.0 "$1" > "$work/inspect.txt"
    for text in "${@:2}"; do
        grep "$text" "$work/inspect.txt" || { echo "$1 does not show: $text"; exit 1; }
    done
}
run() {
    echo "+ gst-launch-1.0 $*"
    limited gst-launch-1.0 -q "$@"
}
expect_size() {
    size="$(wc -c < "$1" | tr -d ' ')"
    [ "$size" = "$2" ] || { echo "$1 has $size bytes and not $2"; exit 1; }
}

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)"
inspect splot "Name  *splot" "Version  *$version" "Filename.*$(basename "$work")"
has_validator="${2:-$(grep -o -m 1 splotvalidate "$work/inspect.txt" || true)}"
inspect splotparse "stream-format: annexb" "alignment: { (string)none, (string)tu }" \
    "alignment: tu" "parsed: true"
inspect splotdec "stream-format: annexb" "alignment: tu"
inspect splotenc "stream-format: annexb" "alignment: tu" "low-delay  *:" "Integer. Range: 0 - 10"

source=(videotestsrc num-buffers=60 ! "video/x-raw,format=I420,width=640,height=360,framerate=30/1")
all_pictures=$((60 * 640 * 360 * 3 / 2))
run "${source[@]}" ! splotenc ! splotdec ! filesink location="$work/direct.yuv"
expect_size "$work/direct.yuv" "$all_pictures"
run "${source[@]}" ! splotenc preset=10 ! filesink location="$work/test.av2"
limited gst-typefind-1.0 "$work/test.av2" | grep "video/x-av2, stream-format=(string)annexb"
run filesrc location="$work/test.av2" ! splotparse ! splotdec ! filesink location="$work/parsed.yuv"
expect_size "$work/parsed.yuv" "$all_pictures"
run filesrc location="$work/test.av2" ! decodebin ! filesink location="$work/found.yuv"
cmp "$work/parsed.yuv" "$work/found.yuv"
limited gst-discoverer-1.0 -v "$work/test.av2" | tee "$work/discoverer.txt"
grep -q "Width: 640" "$work/discoverer.txt"
run filesrc location=tests/fixtures/syn-tip-422-optflow-10bit-132x100-q160.ivf ! \
    splotivfparse ! splotparse ! splotdec ! fakesink
if [ -n "$has_validator" ]; then
    run filesrc location="$work/test.av2" ! splotparse ! \
        splotvalidate strict=true fail-on-error=true ! fakesink
    run "${source[@]}" ! splotenc preset=10 ! splotvalidate fail-on-error=true ! fakesink
fi
echo "The plugin works."
