<p align="center">
  <img src="./docs/assets/hero.svg" alt="gst-plugin-splot — AV2. In your GStreamer pipeline." width="100%">
</p>

<p align="center">
  <b>AV2 for GStreamer.</b><br>
  Elements that parse, decode, encode and validate the next-generation video codec.<br>
  One plugin. Safe Rust. Built on <a href="https://github.com/splotlabs/splot">Splot</a>.
</p>

<p align="center">
  <a href="#play-instantly">Play</a> ·
  <a href="#encode-in-one-element">Encode</a> ·
  <a href="#validate-in-the-pipeline">Validate</a> ·
  <a href="#embed-in-two-lines">Embed</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="#five-elements-in-detail">Elements</a> ·
  <a href="#for-developers">Developers</a>
</p>

<p align="center">
  <a href="https://github.com/splotlabs/gst-plugin-splot/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/splotlabs/gst-plugin-splot/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://av2.aomedia.org/v1.0.0/index.html"><img alt="AV2 spec v1.0.0" src="https://img.shields.io/badge/AV2%20spec-v1.0.0-blueviolet"></a>
  <a href="#build-from-source"><img alt="GStreamer 1.20 or later" src="https://img.shields.io/badge/GStreamer-1.20%2B-0891b2"></a>
  <a href="./LICENSE.md"><img alt="License: PolyForm Noncommercial 1.0.0" src="https://img.shields.io/badge/license-PolyForm%20Noncommercial-blue"></a>
</p>

---

## Three commands. Your first AV2 pipeline.

```bash
# Make it.
gst-launch-1.0 videotestsrc num-buffers=60 ! \
  video/x-raw,format=I420,width=640,height=360,framerate=30/1 ! \
  splotenc ! filesink location=test.av2

# Decode it.
gst-launch-1.0 filesrc location=test.av2 ! splotparse ! splotdec ! videoconvert ! autovideosink

# Watch it.
gst-play-1.0 test.av2
```

That is the whole loop: from raw video to an AV2 stream and back to your screen.
[Build the plugin](#build-from-source) first.

## Play. Instantly.

The plugin has typefinders, so `decodebin` and `gst-play-1.0` play AV2 files without more
configuration.

```bash
gst-play-1.0 test.av2
gst-launch-1.0 filesrc location=test.av2 ! decodebin ! videoconvert ! autovideosink
gst-discoverer-1.0 -v test.av2
```

The last command shows the properties of the file.

Play an IVF file, here one of the test streams. It has 10-bit 4:2:2 video:

```bash
cp tests/fixtures/syn-tip-422-optflow-10bit-132x100-q160.ivf test.ivf
gst-launch-1.0 filesrc location=test.ivf ! splotivfparse ! splotparse ! splotdec ! videoconvert ! autovideosink
```

- A computer without a display can use `fakesink` in place of `videoconvert ! autovideosink`, and
  `gst-play-1.0 --videosink=fakesink`.
- Before GStreamer 1.26, `decodebin3` can lose the end of a file, and the pipeline then does not
  stop. `decodebin` does not have this defect.
- For an IVF file, `gst-discoverer-1.0` shows `video/x-av2-ivf` as a video stream of size 0, and
  the AV2 stream in it with the correct properties.

## Encode. In one element.

`splotenc` encodes raw video. You choose the trade-off:

| You want | Use |
| --- | --- |
| Constant quality | `rate-control=crf crf=20` (the default mode, 1 to 63, a higher value gives fewer bits) |
| Constant quality below a bitrate | `rate-control=capped-crf crf=20 bitrate=4000` (kbit/s) |
| A target bitrate | `rate-control=vbr bitrate=2000` (kbit/s) |
| A constant bitrate | `rate-control=cbr bitrate=2000` (kbit/s) |
| A constant quantizer | `rate-control=constant-qp qp=80` (0 is lossless) |
| More speed | `preset=10` (0 is slowest and best, 10 is fastest) |
| Low latency | `low-delay=true` (each unit goes out before the next picture arrives) |
| Periodic keyframes | `keyframe-interval=60` (pictures) |

```bash
gst-launch-1.0 videotestsrc num-buffers=60 ! \
  video/x-raw,format=I420,width=640,height=360,framerate=30/1 ! \
  splotenc preset=10 rate-control=vbr bitrate=2000 ! filesink location=fast.av2
```

Encode and decode without a file. The encoder gives complete temporal units, so a parser is not
necessary:

```bash
gst-launch-1.0 videotestsrc num-buffers=60 ! \
  video/x-raw,format=I420,width=640,height=360,framerate=30/1 ! \
  splotenc ! splotdec ! fakesink
```

[splotenc](#splotenc) has the formats, the other properties and the limits.

## Validate. In the pipeline.

`splotvalidate` checks a stream against the AV2 specification and passes it on unchanged. It runs
the checks of `splot validate`. Build the plugin with the [`validator` feature](#features) to get
this element.

```bash
gst-launch-1.0 -m filesrc location=test.av2 ! splotparse ! splotvalidate ! fakesink
```

`-m` prints the messages. Each finding has a stable rule name, a severity and a description. It
can also have the section of the AV2 specification and a byte offset.

Check the output of the encoder. The pipeline stops at the first error:

```bash
gst-launch-1.0 videotestsrc num-buffers=60 ! \
  video/x-raw,format=I420,width=640,height=360,framerate=30/1 ! \
  splotenc ! splotvalidate fail-on-error=true ! fakesink
```

## Embed. In two lines.

An application can link the elements. Add the plugin to `Cargo.toml`:

```toml
[dependencies]
gst-plugin-splot = { git = "https://github.com/splotlabs/gst-plugin-splot", rev = "<commit>" }
```

Then register the elements:

```rust
gst::init()?;
gstsplot::plugin_register_static()?;
```

## Build. From source.

You need GStreamer 1.20 or later with its development files, a C linker, and
[rustup](https://rustup.rs).
Rustup installs the Rust version from `rust-toolchain.toml`. `Cargo.lock` pins all crates, and
Cargo downloads the pinned Splot revision.

Install GStreamer:

- **Debian, Ubuntu:**
  `sudo apt install build-essential git libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-plugins-base-apps gstreamer1.0-plugins-good`
- **macOS:** `xcode-select --install` and `brew install pkgconf gstreamer`
- **Windows:** the MSVC 64-bit package from
  [gstreamer.freedesktop.org](https://gstreamer.freedesktop.org/download/), with the development
  files, and the C++ build tools of Visual Studio. Add the `bin` directory of GStreamer to `PATH`
  and its `lib\pkgconfig` directory to `PKG_CONFIG_PATH`.

Then build the plugin:

```bash
git clone https://github.com/splotlabs/gst-plugin-splot
cd gst-plugin-splot
cargo build --release --locked
```

The result is `target/release/libgstsplot.so` (`libgstsplot.dylib` on macOS, `gstsplot.dll` on
Windows). It contains Splot. At run time it needs only GStreamer and GLib.

### Features

`parser`, `decoder` and `encoder` are on by default. `validator` is optional:

```bash
cargo build --release --locked --features validator
```

Use `--no-default-features --features decoder` for a plugin with one function. The other parts of
Splot are then not in the library.

| Feature | Elements |
| --- | --- |
| `parser` | `splotparse`, `splotivfparse` and the typefinders |
| `decoder` | `splotdec` |
| `encoder` | `splotenc` |
| `validator` | `splotvalidate` |

### Install

Use the plugin from the build directory:

```bash
export GST_PLUGIN_PATH="$PWD/target/release"
gst-inspect-1.0 splot
```

`gst-inspect-1.0` shows the name `splot`, the version and the elements. To install the plugin for
one user, copy the library into this directory:

- **Linux, macOS:** `~/.local/share/gstreamer-1.0/plugins/`
- **Windows:** `%LOCALAPPDATA%\gstreamer-1.0\plugins\`

### If the plugin does not load

1. Run `GST_DEBUG=GST_PLUGIN_LOADING:5 gst-inspect-1.0 splot`. The log names the library that is
   missing.
2. List the libraries that the plugin needs: `ldd libgstsplot.so`, `otool -L libgstsplot.dylib` or
   `dumpbin /dependents gstsplot.dll`. All of them must come from the GStreamer installation that
   runs the plugin. A plugin from a Homebrew build does not load in the GStreamer framework for
   macOS, and the reverse.
3. GStreamer remembers a plugin that did not load. `gst-inspect-1.0 -b` lists such plugins. Set
   `GST_REGISTRY` to the path of a new file to start with an empty registry.

## Five elements. In detail.

| Element | Function |
| --- | --- |
| `splotparse` | Finds the temporal units of a raw stream and describes the video in the caps |
| `splotdec` | Decodes temporal units to raw video |
| `splotenc` | Encodes raw video |
| `splotivfparse` | Reads IVF files with AV2 video |
| `splotvalidate` | Checks a stream against the AV2 specification and passes it on unchanged |

`gst-inspect-1.0 <element>` describes all properties and caps. Set the properties before the
element goes to `PAUSED`.

### splotparse

Accepts data that starts and ends at any position, or complete units. Each output buffer is one
temporal unit. The caps contain the size, the bit depth and the chroma format, and the frame rate
and the colors if the stream has them. An aligned unit goes out before the next one arrives.

- A raw stream has no timestamps. The first unit gets the decoding timestamp 0, and the decoder
  counts from there with the frame rate. When the stream has no frame rate, give the rate:
  `filesrc location=test.av2 ! video/x-av2,stream-format=annexb,alignment=none,framerate=30/1 ! splotparse`.
- Timestamps from upstream stay unchanged, with one exception. When two buffers in sequence have
  the same timestamp, the second unit has none.
- When one buffer contains several units, the first one has its timestamps and no unit has its
  duration. Before GStreamer 1.28 no unit has a duration.
- The buffer offset is the position of the unit in the input of the element.
- A raw file seeks only to its start. Use a container with timestamps for other positions.
- An incomplete unit at the end of the stream gives a warning and no output. A unit larger than
  256 MiB is an error.

### splotdec

Output formats: I420, Y42B, Y444, GBR and GRAY8, and I420_10LE, I422_10LE, Y444_10LE, GBR_10LE and
GRAY10_LE32 for 10-bit video.

- `frame-delay` is the number of units in work at the same time. A live source uses 1, which adds
  no latency. Other sources use the number of threads. The latency query gives the result. It
  assumes 30 pictures in a second when the stream gives no frame rate.
- `threads` is the number of decoder threads. 0 gives one thread for each logical CPU.
- Each picture has the timestamp of the unit that shows it. An IVF record can contain several
  units with one timestamp, and only the first unit has it. The decoder then adds the duration of
  one picture for each later unit.
- When a new segment starts without a flush, a picture of the old segment can arrive late.
  A GAP event can start the new segment before its first picture. A late picture gets the highest
  timestamp of the pictures in the new segment, or no timestamp if none is available.
- A temporal unit can contain pictures of several layers. Each picture is one buffer with the
  timestamp of the unit. A layer can show a later unit before another layer shows a held picture.
  The buffer of that picture then has an earlier time than the buffer before it. `extended-layer`
  and `embedded-layer` select one layer. The caps change when the size changes. When units have no
  timestamps of their own, as the later units of an IVF record, and the first layer is not in each
  unit, this layer can get times that are too early.
- After a damaged unit the decoder posts a warning, continues at the next random access point and
  asks for a keyframe. The units that it has in work at that time are lost. Until the next picture,
  only the first unit that fails counts as an error for `max-errors`. The times do not count the lost
  pictures. When the random access point is a later unit of an IVF record, its picture has the
  timestamp of the record, or the time after the previous picture if that is later.
- The decoder copies each picture into a buffer of the next element. This also applies when that
  element keeps the buffer after the decoder stops.
- The caps do not contain HDR metadata or the scan type.

### splotenc

Accepts the formats of `splotdec`. Each output buffer is the temporal unit of one picture.

- `preset` goes from 0 (slowest) to 10 (fastest). `preset-overrides` changes single fields of the
  preset. `threads` does not change the output.
- `rate-control` selects `constant-qp`, `crf`, `capped-crf`, `vbr` or `cbr`, and `qp`, `crf`,
  `bitrate`, `buffer` and `initial-buffer` are its values.
- The encoder reads pictures in advance, and the latency query gives the resulting delay.
  `lookahead` sets the minimum number of pictures to read in advance; it increases latency only
  when above what the encoder already buffers for its mini-GOPs and rate control. A value below the
  mini-GOP size is an error. That size is 8 by default, and 1 for `low-delay`.
- `low-delay=true` gives each unit before the next picture arrives. It does not permit a
  `lookahead` above 1.
- `keyframe-interval` is the distance of the periodic keyframes. A `force-key-unit` event also
  gives a keyframe. New caps start a new sequence. GStreamer does not pass on a change of only the
  HDR metadata, so the stream then keeps the old metadata.
- For a `force-key-unit` request without a running time, GStreamer sends the event downstream with
  the next keyframe that goes out. An older keyframe can still be in the encoder. Give a running
  time when an element such as a muxer uses that event.
- `rate-control=cbr`, `vbr` and `capped-crf` need a constant frame rate. Interlaced video is not
  supported.

### splotivfparse

Reads an IVF file with the FourCC `AV02`. One record can contain several temporal units, so use
`splotparse` after it. The timestamps come from the records, and the buffer offset is the position
of the data in the file. The frame rate is the time base of the file, if that gives less than 1000
pictures in a second. Seeks start at a keyframe.

### splotvalidate

Runs the checks of `splot validate` and posts the element message `splot-diagnostic` for each
finding. At the end of the stream it posts `splot-validation` with the verdict and the totals. The
fields are:

| Message | Field | Type | Content |
| --- | --- | --- | --- |
| `splot-diagnostic` | `rule-id` | string | Stable name of the rule |
| | `severity` | string | `error`, `warning` or `info` |
| | `spec-section` | string | Section of the AV2 specification (optional) |
| | `byte-offset` | uint64 | Position in bytes from the first input byte after the start or a flush (optional) |
| | `bit-offset` | uint | Bit in that byte, 0 is the most significant one (optional) |
| | `message` | string | Description |
| `splot-validation` | `completion` | string | `end-of-stream` or `failed` |
| | `acceptable` | boolean | Verdict |
| | `errors`, `warnings`, `info` | uint64 | Number of findings |
| | `omitted` | uint64 | Findings above `max-diagnostics`, which have no message |
| | `checked-obus`, `malformed-units` | uint64 | Number of checked OBUs and of units with a damaged structure |
| | `checked-bytes` | uint64 | End position of the last checked OBU |

| Property | Default | Function |
| --- | --- | --- |
| `strict` | `false` | A warning also makes the stream not acceptable |
| `fail-on-error` | `false` | Stop with an error at the first finding that makes the stream not acceptable |
| `max-diagnostics` | 100 | Number of findings with a message for each stream |
| `post-messages` | `true` | Post the messages. `fail-on-error` also works without them |

- A flush drops the open stream without a verdict. A stream without data has no verdict.
- After a discontinuity the checks start again as for a new stream, and the totals and the
  positions continue. Units that need the lost data, for example its sequence header, give errors.
- A new segment has no effect.
- After an error from `fail-on-error` the element accepts no data until a flush or a restart.
- `splotparse` does not pass on an incomplete unit, so look also for its warning.

### Caps

No GStreamer release defines AV2 caps. These are conventions of this project, and an upstream
definition will replace them:

| Caps | Content |
| --- | --- |
| `video/x-av2, stream-format=annexb, alignment=none` | Length-delimited OBUs (AV2 Annex B), cut at any position |
| `video/x-av2, stream-format=annexb, alignment=tu` | One complete temporal unit in each buffer |
| `video/x-av2-ivf` | An IVF file with the FourCC `AV02` |

`splotdec` and `splotvalidate` need `alignment=tu`. `splotenc` gives it, and `splotparse` makes it.
IVF files with other codecs keep `video/x-ivf` and the `ivfparse` element of GStreamer. This plugin
drops `splotivfparse` when the oldest supported GStreamer release reads `AV02`.

## Where it stands.

Splot and this plugin are pre-alpha software. Caps and properties can change.

## For developers.

[AGENTS.md](AGENTS.md) has the layout and the rules of the code.

### Test

```bash
cargo fmt --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-features --locked
scripts/check-installed.sh target/release
```

The last command installs the library in an empty directory and runs the pipelines of this guide
without a display. Windows needs the Bash of Git for it.

CI runs these commands with Rust 1.100.0 and:

| System | GStreamer |
| --- | --- |
| Ubuntu 22.04, x86-64 | 1.20 |
| Ubuntu 24.04, x86-64 | 1.24 |
| macOS, Arm | 1.28 (Homebrew) |
| Windows, x86-64 | 1.28 (MSVC) |

For the last command, CI builds the library with `--profile ci-release`. That profile is `release`
without the link-time optimization, because a cache cannot keep the result of that optimization.

CI does not test Linux on Arm, macOS on Intel, output on a display, or `gst-play-1.0`.

### Measure

`examples/measure.rs` compares the elements with the Rust decoder and encoder that they use. It
prints a checksum of the pictures and timestamps of each path, so a difference in the output is
visible:

```bash
cargo run --release --example measure -- test.ivf
cargo run --release --example measure -- test.ivf --frame-delay 1
cargo run --release --example measure -- tests/fixtures/syn-frame-sef-families-64x64.ivf --encode 60
```

`test.ivf` is the file from [Play](#play-instantly). `--encode` needs 8-bit 4:2:0 video with a
width that 8 divides, so its command uses another test stream.

The comment at the start of the file describes the paths and the values. Close other programs
first, and compare only values from the same run.

### Use a local Splot

To test a change of Splot, tell Cargo to use the crates of your checkout for one command:

```bash
cargo test --all-features --config 'paths=["../splot/crates"]'
```

This works while the checkout has the crate version and the dependencies of the pinned revision.
It changes no file, so the next command without `--config` uses the pinned revision again. To move
the pin, change each `rev` in `Cargo.toml` to the same commit of Splot `main`, and run
`cargo check --all-features`, which updates `Cargo.lock`.

## License.

[PolyForm Noncommercial 1.0.0](LICENSE.md). Uses outside that license, which includes typical
commercial deployments, need a separate written license from Bartosz Tomczyk
(bartekplus@gmail.com). GStreamer is a separate project with its own license.

This repository does not accept outside contributions yet. You can report a problem in an issue.
