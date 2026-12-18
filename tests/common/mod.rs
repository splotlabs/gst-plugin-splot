// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Fixtures and buffers for the element tests.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod picture;

use gst::prelude::*;
use gst_check::Harness;
use splot_parser::UnitReader;
use std::path::PathBuf;
use std::sync::Once;

pub const UNITS: &str = "video/x-av2,stream-format=annexb,alignment=tu";
pub const BYTE_STREAM: &str = "video/x-av2,stream-format=annexb,alignment=none";

/// Raw streams with one and with two layers, and IVF files with hidden, shown-again and
/// reordered pictures. In the last raw stream, one layer starts again in the third unit.
pub const FIXTURES: [&str; 12] = [
    "syn-2seq-crop-intra-64x64.obu",
    "syn-mlayer2-crossref-8bit.obu",
    "syn-mlayer2-derived-sef-8bit.obu",
    "syn-msdo-two-streams-10bit.obu",
    "syn-xlayer-independent-reset-8bit.obu",
    "syn-crop-intra-64x64-q80.ivf",
    "syn-frame-olk-leading-ra-64x64.ivf",
    "syn-frame-sef-families-64x64.ivf",
    "syn-masked-mono-128x96-q150.ivf",
    "syn-scaled-random-420-10bit-200x150-q200.ivf",
    "syn-tip-422-optflow-10bit-132x100-q160.ivf",
    "syn-warp-wedge-444-10bit-160x120-q180.ivf",
];

pub fn init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        gst::init().unwrap();
        gstsplot::plugin_register_static().unwrap();
    });
}

pub fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The temporal units of a fixture without its container.
pub fn units(name: &str) -> Vec<Vec<u8>> {
    let mut reader = UnitReader::new(std::fs::File::open(path(name)).unwrap());
    let mut units = Vec::new();
    while let Some(unit) = reader.next_unit().unwrap() {
        units.push(unit.bytes.to_vec());
    }
    units
}

pub fn buffer(data: &[u8]) -> gst::Buffer {
    init();
    gst::Buffer::from_slice(data.to_vec())
}

/// A buffer of 40 ms at `index` × 40 ms.
pub fn timed_buffer(data: &[u8], index: u64) -> gst::Buffer {
    let mut buffer = buffer(data);
    let buffer_ref = buffer.get_mut().unwrap();
    buffer_ref.set_pts(40 * index * gst::ClockTime::MSECOND);
    buffer_ref.set_duration(40 * gst::ClockTime::MSECOND);
    buffer
}

pub fn bytes(buffer: &gst::BufferRef) -> Vec<u8> {
    buffer.map_readable().unwrap().to_vec()
}

/// A harness for the element of `description` with a bus for its messages.
pub fn harness(description: &str, caps: &str) -> Harness {
    init();
    let mut harness = Harness::new_parse(description);
    harness.element().unwrap().set_bus(Some(&gst::Bus::new()));
    harness.set_src_caps_str(caps);
    harness
}

pub fn pull_all(harness: &mut Harness) -> Vec<gst::Buffer> {
    std::iter::from_fn(|| harness.try_pull()).collect()
}

/// The messages that the element posted since the previous call.
pub fn messages(harness: &Harness) -> Vec<gst::Message> {
    let bus = harness.element().unwrap().bus().unwrap();
    std::iter::from_fn(|| bus.pop()).collect()
}

pub fn launch(description: &str) -> gst::Pipeline {
    init();
    let pipeline = gst::parse::launch(description).unwrap();
    pipeline.downcast().unwrap()
}

/// `filesrc` for a file of any path.
pub fn filesrc(path: &std::path::Path) -> String {
    let path = path.to_str().unwrap();
    let path = path.replace('\\', r"\\").replace('"', r#"\""#);
    format!("filesrc location=\"{path}\"")
}

pub fn appsink(pipeline: &gst::Pipeline, name: &str) -> gst_app::AppSink {
    pipeline.by_name(name).unwrap().downcast().unwrap()
}

/// The error or the warning that an element posted.
pub fn error(pipeline: &gst::Pipeline) -> Option<String> {
    let bus = pipeline.bus().unwrap();
    let message = bus.pop_filtered(&[gst::MessageType::Error, gst::MessageType::Warning])?;
    Some(format!("{message:?}"))
}

/// Starts `pipeline`.
///
/// # Panics
/// Panics with the error of the element that cannot start.
pub fn play(pipeline: &gst::Pipeline) {
    let result = pipeline.set_state(gst::State::Playing);
    assert!(result.is_ok(), "no start: {:?}", error(pipeline));
}

/// The result of `call`, which must end in 60 s. A test that holds buffers of a pool releases
/// them when it fails, so the call can end then.
pub fn within<T: Send + 'static>(what: &str, call: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || sender.send(call()));
    let limit = std::time::Duration::from_secs(60);
    receiver
        .recv_timeout(limit)
        .unwrap_or_else(|_| panic!("{what} does not end"))
}

/// The next sample of `sink`.
///
/// # Panics
/// Panics with the error of an element when no sample comes for a minute.
pub fn sample(pipeline: &gst::Pipeline, sink: &gst_app::AppSink) -> gst::Sample {
    let sample = sink.try_pull_sample(60 * gst::ClockTime::SECOND);
    sample.unwrap_or_else(|| panic!("no sample: {:?}", error(pipeline)))
}

/// The samples that `sink` gets up to the end of the stream.
///
/// # Panics
/// Panics when an element posts an error or a warning, or when no sample comes for a minute.
pub fn samples(pipeline: &gst::Pipeline, sink: &gst_app::AppSink) -> Vec<gst::Sample> {
    let mut samples = Vec::new();
    while let Some(sample) = sink.try_pull_sample(60 * gst::ClockTime::SECOND) {
        samples.push(sample);
    }
    let error = error(pipeline);
    assert!(error.is_none() && sink.is_eos(), "no end: {error:?}");
    samples
}

/// The output of the elements in `description` up to the end of the stream.
pub fn collect(description: &str) -> Vec<gst::Sample> {
    let pipeline = launch(&format!("{description} ! appsink name=sink sync=false"));
    play(&pipeline);
    let samples = samples(&pipeline, &appsink(&pipeline, "sink"));
    pipeline.set_state(gst::State::Null).unwrap();
    samples
}
