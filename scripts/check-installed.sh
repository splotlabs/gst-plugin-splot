#!/usr/bin/env bash
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>
#
# Loads the plugin from a directory with an empty registry and runs the pipelines of README.md.
# Usage: scripts/check-installed.sh <directory with the library>
set -euo pipefail

export GST_PLUGIN_PATH="${1:?usage: check-installed.sh <directory>}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export GST_REGISTRY="$work/registry.bin"
# gst-launch on Windows needs forward slashes.
command -v cygpath > /dev/null && work="$(cygpath -m "$work")"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)"
gst-inspect-1.0 splot | tee "$work/inspect.txt"
grep -q "Name  *splot" "$work/inspect.txt"
grep -q "Version  *$version" "$work/inspect.txt"

source=(videotestsrc num-buffers=60 ! "video/x-raw,format=I420,width=640,height=360,framerate=30/1")
run() {
    echo "+ gst-launch-1.0 $*"
    gst-launch-1.0 -q "$@"
}
run "${source[@]}" ! splotenc ! splotdec ! fakesink
run "${source[@]}" ! splotenc preset=10 ! filesink location="$work/test.av2"
gst-typefind-1.0 "$work/test.av2" | grep "video/x-av2, stream-format=(string)annexb"
run filesrc location="$work/test.av2" ! splotparse ! splotdec ! fakesink
run filesrc location="$work/test.av2" ! decodebin ! fakesink
run filesrc location=tests/fixtures/syn-tip-422-optflow-10bit-132x100-q160.ivf ! \
    splotivfparse ! splotparse ! splotdec ! fakesink
if gst-inspect-1.0 --exists splotvalidate; then
    run filesrc location="$work/test.av2" ! splotparse ! \
        splotvalidate strict=true fail-on-error=true ! fakesink
fi
echo "The plugin works."
