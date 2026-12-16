// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotdec` gives the pictures of the Rust decoder with the timing of the input.

#![cfg(feature = "decoder")]
#![allow(clippy::unwrap_used)]

mod common;

use common::picture::{reference, reference_with, sample_shown};
use common::{
    FIXTURES, UNITS, appsink, buffer, harness, launch, messages, pull_all, samples, timed_buffer,
    units,
};
use gst::prelude::*;
use gst_check::Harness;
use gst_video::{VideoFormat, VideoInfo};
use splot_decode::{
    DecoderSettings, EmbeddedLayerId, EmbeddedLayerSelection, ExtendedLayerId,
    ExtendedLayerSelection,
};

const FRAME: gst::ClockTime = gst::ClockTime::from_mseconds(40);

/// The output of `splotdec`, with the caps of each buffer.
fn pull_samples(harness: &mut Harness) -> Vec<(gst::Buffer, VideoInfo)> {
    let mut output = Vec::new();
    let mut info = None;
    while let Some(event) = harness.try_pull_event() {
        if let gst::EventView::Caps(caps) = event.view() {
            info = Some(VideoInfo::from_caps(caps.caps()).unwrap());
        }
    }
    while let Some(buffer) = harness.try_pull() {
        output.push((buffer, info.clone().unwrap()));
    }
    output
}

fn decoder(frame_delay: u32) -> Harness {
    let description = format!("splotdec threads=4 frame-delay={frame_delay}");
    harness(&description, &format!("{UNITS},framerate=25/1"))
}

/// Decodes `inputs` in a pipeline, so each output has its own caps.
fn decode(inputs: Vec<gst::Buffer>, properties: &str) -> Vec<gst::Sample> {
    let pipeline = launch(&format!(
        "appsrc name=src format=time caps={UNITS} ! splotdec {properties} \
         ! appsink name=sink sync=false"
    ));
    let source = pipeline.by_name("src").unwrap();
    let source = source.downcast::<gst_app::AppSrc>().unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    for input in inputs {
        source.push_buffer(input).unwrap();
    }
    source.end_of_stream().unwrap();
    let samples = samples(&pipeline, &appsink(&pipeline, "sink"));
    pipeline.set_state(gst::State::Null).unwrap();
    samples
}

#[test]
fn pictures_are_the_pictures_of_the_rust_decoder() {
    for name in FIXTURES {
        let units = units(name);
        let reference = reference(&units);
        // Each unit gets the time at which its first picture is shown.
        let mut order: Vec<u64> = reference.iter().map(|(unit, _)| *unit).collect();
        order.dedup();
        let inputs: Vec<_> = (0..)
            .zip(&units)
            .map(|(unit, data)| {
                let position = order.iter().position(|&shown| shown == unit);
                timed_buffer(data, position.unwrap_or(order.len()) as u64)
            })
            .collect();
        for frame_delay in [1, 2, 5] {
            let output = decode(
                inputs.clone(),
                &format!("threads=4 frame-delay={frame_delay}"),
            );
            assert_eq!(output.len(), reference.len(), "{name}");
            for (sample, (unit, expected)) in output.iter().zip(&reference) {
                assert!(sample_shown(sample) == *expected, "{name}, unit {unit}");
                let position = order.iter().position(|shown| shown == unit).unwrap() as u64;
                let buffer = sample.buffer().unwrap();
                assert_eq!(buffer.pts(), Some(FRAME * position), "{name}, unit {unit}");
                assert_eq!(buffer.duration(), Some(FRAME), "{name}, unit {unit}");
            }
        }
    }
}

#[test]
fn formats_follow_the_stream() {
    let cases = [
        ("syn-crop-intra-64x64-q80.ivf", VideoFormat::I420),
        ("syn-masked-mono-128x96-q150.ivf", VideoFormat::Gray8),
        (
            "syn-scaled-random-420-10bit-200x150-q200.ivf",
            VideoFormat::I42010le,
        ),
        (
            "syn-tip-422-optflow-10bit-132x100-q160.ivf",
            VideoFormat::I42210le,
        ),
        (
            "syn-warp-wedge-444-10bit-160x120-q180.ivf",
            VideoFormat::Y44410le,
        ),
    ];
    for (name, format) in cases {
        let inputs = units(name).iter().map(|unit| buffer(unit)).collect();
        let caps = decode(inputs, "")[0].caps_owned().unwrap();
        assert_eq!(
            VideoInfo::from_caps(&caps).unwrap().format(),
            format,
            "{name}"
        );
    }
}

#[test]
fn a_picture_goes_out_before_the_next_unit() {
    let units = units("syn-frame-sef-families-64x64.ivf");
    // The harness is a live source.
    let mut harness = decoder(0);
    for (index, unit) in (0..).zip(&units) {
        harness.push(timed_buffer(unit, index)).unwrap();
        let output = harness.try_pull().unwrap();
        assert_eq!(output.pts(), Some(FRAME * index));
    }
}

#[test]
fn unknown_and_repeated_timestamps_do_not_lose_pictures() {
    let units = units("syn-scaled-random-420-10bit-200x150-q200.ivf");
    let reference = reference(&units);
    let unknown = units.iter().map(|unit| buffer(unit)).collect();
    let repeated = units.iter().map(|unit| timed_buffer(unit, 3)).collect();
    for inputs in [unknown, repeated] {
        let output = decode(inputs, "");
        assert_eq!(output.len(), reference.len());
        for (sample, (_, expected)) in output.iter().zip(&reference) {
            assert!(sample_shown(sample) == *expected);
        }
    }
}

#[test]
fn known_timestamps_have_priority_over_the_frame_rate() {
    let units = units("syn-frame-sef-families-64x64.ivf");
    let ms = gst::ClockTime::from_mseconds;
    // The frame rate gives 40 ms for a picture.
    let inputs = [Some(0), Some(5), None, Some(47)];
    let expected = [0, 5, 45, 47].map(|time| Some(ms(time)));
    let mut harness = decoder(1);
    for (unit, time) in units.iter().zip(inputs) {
        let mut input = buffer(unit);
        input.get_mut().unwrap().set_pts(time.map(ms));
        harness.push(input).unwrap();
    }
    harness.push_event(gst::event::Eos::new());
    let output = pull_all(&mut harness);
    let times: Vec<_> = output.iter().map(|buffer| buffer.pts()).collect();
    assert_eq!(times, expected);
}

#[test]
fn a_layer_selection_gives_one_picture_for_each_unit() {
    let extended = |layer| {
        let layer = ExtendedLayerSelection::Target(ExtendedLayerId::from_bits(layer));
        DecoderSettings::default().with_extended_layer_selection(layer)
    };
    let embedded = |layer| {
        let layer = EmbeddedLayerSelection::Target(EmbeddedLayerId::from_bits(layer));
        DecoderSettings::default().with_embedded_layer_selection(layer)
    };
    let two_streams = "syn-msdo-two-streams-10bit.obu";
    let two_sizes = "syn-mlayer2-crossref-8bit.obu";
    let cases = [
        (two_streams, "extended-layer=2", extended(2)),
        (two_streams, "extended-layer=9", extended(9)),
        (two_sizes, "embedded-layer=0", embedded(0)),
        (two_sizes, "embedded-layer=1", embedded(1)),
    ];
    for (name, property, settings) in cases {
        let units = units(name);
        let inputs = units.iter().map(|unit| buffer(unit)).collect();
        let output = decode(inputs, property);
        assert_eq!(output.len(), units.len(), "{name}, {property}");
        for (sample, (_, expected)) in output.iter().zip(reference_with(&units, &settings)) {
            assert!(sample_shown(sample) == expected, "{name}, {property}");
        }
    }
}

#[test]
fn the_latency_is_the_time_of_the_units_in_work() {
    let units = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    for (frame_delay, expected) in [(0, 0), (3, 2)] {
        let mut harness = decoder(frame_delay);
        harness.push(timed_buffer(&units[0], 0)).unwrap();
        harness.push_event(gst::event::Eos::new());
        assert!(harness.try_pull().is_some());
        let mut query = gst::query::Latency::new();
        let pad = harness.element().unwrap().static_pad("src").unwrap();
        assert!(pad.query(&mut query));
        assert_eq!(query.result().1, FRAME * expected);
    }
}

#[test]
fn a_long_picture_duration_does_not_stop_the_decoder() {
    let units = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    let caps = format!("{UNITS},framerate=1/2147483647");
    let mut harness = harness("splotdec frame-delay=100", &caps);
    for (index, unit) in (0..).zip(&units) {
        harness.push(timed_buffer(unit, index)).unwrap();
    }
    harness.push_event(gst::event::Eos::new());
    assert_eq!(pull_all(&mut harness).len(), reference(&units).len());
    assert_eq!(
        messages(&harness)
            .iter()
            .filter(|m| m.type_() == gst::MessageType::Error)
            .count(),
        0
    );
}

#[test]
fn a_flush_discards_the_pictures_before_it() {
    let units = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    let reference = reference(&units);
    let mut harness = decoder(5);
    for (index, unit) in (0..).zip(&units[..8]) {
        harness.push(timed_buffer(unit, index)).unwrap();
    }
    harness.push_event(gst::event::FlushStart::new());
    harness.push_event(gst::event::FlushStop::new(true));
    pull_samples(&mut harness);
    harness.push_event(gst::event::Segment::new(&gst::FormattedSegment::<
        gst::ClockTime,
    >::new()));
    for (index, unit) in (100..).zip(&units) {
        harness.push(timed_buffer(unit, index)).unwrap();
    }
    harness.push_event(gst::event::Eos::new());
    let output = pull_all(&mut harness);
    assert_eq!(output.len(), reference.len());
    assert!(
        output
            .iter()
            .all(|buffer| buffer.pts() >= Some(FRAME * 100))
    );
}

#[test]
fn a_damaged_unit_gives_a_warning_and_decoding_continues() {
    let units = units("syn-2seq-crop-intra-64x64.obu");
    let mut damaged = units[0].clone();
    let end = damaged.len() - 1;
    damaged[end / 2..end].fill(0xff);
    let mut harness = decoder(1);
    harness.push(timed_buffer(&units[0], 0)).unwrap();
    harness.push(timed_buffer(&damaged, 1)).unwrap();
    harness.push(timed_buffer(&units[1], 2)).unwrap();
    harness.push(timed_buffer(&units[0], 3)).unwrap();
    harness.push_event(gst::event::Eos::new());
    let times: Vec<_> = pull_all(&mut harness).iter().map(|b| b.pts()).collect();
    assert_eq!(times, [0, 2, 3].map(|index| Some(FRAME * index)));
    let warnings = messages(&harness);
    let is_warning = |message: &gst::Message| message.type_() == gst::MessageType::Warning;
    assert_eq!(warnings.iter().filter(|m| is_warning(m)).count(), 1);
}

#[test]
fn a_start_in_the_middle_waits_for_a_random_access_point() {
    let units = units("syn-scaled-random-420-10bit-200x150-q200.ivf");
    let pictures = reference(&units).len();
    let inputs = units[1..].iter().chain(&units);
    let inputs = (0..)
        .zip(inputs)
        .map(|(index, unit)| timed_buffer(unit, index))
        .collect();
    assert_eq!(decode(inputs, "frame-delay=1").len(), pictures);
}

#[test]
fn a_downstream_stop_ends_decoding() {
    let units = units("syn-frame-sef-families-64x64.ivf");
    let mut harness = decoder(1);
    harness.sinkpad().unwrap().set_active(false).unwrap();
    assert_eq!(
        harness.push(timed_buffer(&units[0], 0)),
        Err(gst::FlowError::Flushing)
    );
}
