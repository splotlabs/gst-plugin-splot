# gst-plugin-splot

AV2 video for GStreamer, built on the [Splot](https://github.com/splotlabs/splot) codec.

| Element | Function |
| --- | --- |
| `splotparse` | Finds the temporal units of a raw stream and describes the video in the caps |
| `splotdec` | Decodes temporal units to raw video |
| `splotenc` | Encodes raw video |
| `splotivfparse` | Reads IVF files with AV2 video |
| `splotvalidate` | Checks a stream against the AV2 specification and passes it on unchanged |

The plugin also has typefinders, so `decodebin` and `gst-play-1.0` play AV2 files without more
configuration. Splot and this plugin are pre-alpha software. Caps and properties can change.

## Build

You need GStreamer 1.20 or later with its development files, and [rustup](https://rustup.rs).
Rustup installs the Rust version from `rust-toolchain.toml`. `Cargo.lock` pins all crates, and
Cargo downloads the pinned Splot revision.

Install GStreamer:

- **Debian, Ubuntu:**
  `sudo apt install libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-plugins-good`
- **macOS:** `brew install pkgconf gstreamer`
- **Windows:** the MSVC 64-bit package from
  [gstreamer.freedesktop.org](https://gstreamer.freedesktop.org/download/), with the development
  files. Add its `bin` directory to `PATH` and its `lib\pkgconfig` directory to
  `PKG_CONFIG_PATH`.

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

## Install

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

## Use

Encode a file and play it:

```bash
gst-launch-1.0 videotestsrc num-buffers=60 ! video/x-raw,format=I420,width=640,height=360,framerate=30/1 ! splotenc ! filesink location=test.av2
gst-launch-1.0 filesrc location=test.av2 ! splotparse ! splotdec ! videoconvert ! autovideosink
gst-play-1.0 test.av2
```

Encode and decode without a file. The encoder gives complete temporal units, so a parser is not
necessary:

```bash
gst-launch-1.0 videotestsrc num-buffers=60 ! video/x-raw,format=I420,width=640,height=360,framerate=30/1 ! splotenc ! splotdec ! fakesink
```

Play an IVF file:

```bash
gst-launch-1.0 filesrc location=test.ivf ! splotivfparse ! splotparse ! splotdec ! videoconvert ! autovideosink
```

Check a stream (with the `validator` feature). `-m` prints the messages:

```bash
gst-launch-1.0 -m filesrc location=test.av2 ! splotparse ! splotvalidate ! fakesink
```

A computer without a display can use `fakesink` in place of `videoconvert ! autovideosink`, and
`gst-play-1.0 --videosink=fakesink`.

## Elements

`gst-inspect-1.0 <element>` describes all properties and caps. Set the properties before the
element goes to `PAUSED`.

### splotparse

Accepts data that starts and ends at any position, or complete units. Each output buffer is one
temporal unit. The caps contain the size, the bit depth and the chroma format, and the frame rate
and the colors if the stream has them. An aligned unit goes out before the next one arrives.

- A raw stream has no timestamps. When it also has no frame rate, give the rate:
  `filesrc location=test.av2 ! video/x-av2,stream-format=annexb,alignment=none,framerate=30/1 ! splotparse`.
- Timestamps from upstream stay unchanged. Before GStreamer 1.28 the output has no duration.
- A raw file seeks only to its start. Use a container with timestamps for other positions.
- An incomplete unit at the end of the stream gives a warning and no output.

### splotdec

Output formats: I420, Y42B, Y444, GBR and GRAY8, and I420_10LE, I422_10LE, Y444_10LE, GBR_10LE and
GRAY10_LE32 for 10-bit video.

- `frame-delay` is the number of units in work at the same time. A live source uses 1, which adds
  no latency. Other sources use the number of threads. The latency query gives the result.
- A temporal unit can contain pictures of several layers. Each picture is one buffer with the
  timestamp of the unit. `extended-layer` and `embedded-layer` select one layer. The caps change
  when the size changes.
- After a damaged unit the decoder posts a warning, continues at the next random access point and
  asks for a keyframe.
- The caps do not contain HDR metadata.

### splotenc

Accepts the formats of `splotdec`. Each output buffer is the temporal unit of one picture.

- `preset` goes from 0 (slowest) to 10 (fastest). `rate-control` selects `constant-qp`, `crf`,
  `capped-crf`, `vbr` or `cbr`, and `qp`, `crf`, `bitrate` and `buffer` are its values.
- The encoder reads pictures in advance, and the latency query gives their number.
  `low-delay=true` gives each unit before the next picture arrives.
- A `force-key-unit` event gives a keyframe. New caps start a new sequence.
- Interlaced video is not supported.

### splotivfparse

Reads an IVF file with the FourCC `AV02`. One record can contain several temporal units, so use
`splotparse` after it. The timestamps come from the records. Seeks start at a keyframe.

### splotvalidate

Runs the checks of `splot validate` and posts the element message `splot-diagnostic` for each
finding. At the end of the stream it posts `splot-validation` with the verdict and the totals. The
fields are:

| Message | Field | Type | Content |
| --- | --- | --- | --- |
| `splot-diagnostic` | `rule-id` | string | Stable name of the rule |
| | `severity` | string | `error`, `warning` or `info` |
| | `spec-section` | string | Section of the AV2 specification (optional) |
| | `byte-offset` | uint64 | Position in bytes from the first input byte after the start, a flush or a discontinuity (optional) |
| | `bit-offset` | uint | Bit in that byte, 0 is the most significant one (optional) |
| | `message` | string | Description |
| `splot-validation` | `completion` | string | `end-of-stream` or `failed` |
| | `acceptable` | boolean | Verdict |
| | `errors`, `warnings`, `info` | uint64 | Number of findings |
| | `omitted` | uint64 | Findings above `max-diagnostics`, which have no message |
| | `checked-obus`, `checked-bytes`, `malformed-units` | uint64 | Checked part of the stream |

| Property | Default | Function |
| --- | --- | --- |
| `strict` | `false` | A warning also makes the stream not acceptable |
| `fail-on-error` | `false` | Stop with an error at the first finding that makes the stream not acceptable |
| `max-diagnostics` | 100 | Number of findings with a message for each stream |
| `post-messages` | `true` | Post the messages. `fail-on-error` also works without them |

A flush or a discontinuity drops the open stream without a verdict. `splotparse` does not pass on
an incomplete unit, so look also for its warning.

## Caps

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

## Use in an application

An application can link the elements:

```toml
[dependencies]
gst-plugin-splot = { git = "https://github.com/splotlabs/gst-plugin-splot", rev = "<commit>" }
```

```rust
gst::init()?;
gstsplot::plugin_register_static()?;
```

## Test

```bash
cargo fmt --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-features --locked
scripts/check-installed.sh target/release
```

The last command loads the library with an empty registry and runs the pipelines of this guide
without a display.

CI runs these commands with Rust 1.100.0 and:

| System | GStreamer |
| --- | --- |
| Ubuntu 22.04, x86-64 | 1.20 |
| Ubuntu 24.04, x86-64 | 1.24 |
| macOS, Arm | 1.28 (Homebrew) |
| Windows, x86-64 | 1.28 (MSVC) |

### Use a local Splot

To test a change of Splot, tell Cargo to use the crates of your checkout for one command:

```bash
cargo test --all-features --config 'paths=["../splot/crates"]'
```

This works while the checkout has the crate version and the dependencies of the pinned revision.
It changes no file, so the next command without `--config` uses the pinned revision again. To move
the pin, change each `rev` in `Cargo.toml` to the same commit of Splot `main`, and run
`cargo check --all-features`, which updates `Cargo.lock`.

## License

[PolyForm Noncommercial 1.0.0](LICENSE.md). Uses outside that license, which includes typical
commercial deployments, need a separate written license from Bartosz Tomczyk
(bartekplus@gmail.com). GStreamer is a separate project with its own license.

This repository does not accept outside contributions yet. You can report a problem in an issue.
