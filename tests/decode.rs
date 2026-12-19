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
use gst_video::prelude::*;
use gst_video::{VideoFormat, VideoInfo};
use splot_decode::{
    DecoderSettings, EmbeddedLayerId, EmbeddedLayerSelection, ExtendedLayerId,
    ExtendedLayerSelection,
};
use splot_encode::{Config, Encoder, SourceFrame};

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// The timestamps of `output` in frames. A timestamp between two frames fails the test.
fn frames(output: &[gst::Buffer]) -> Vec<u64> {
    let frame = |buffer: &gst::Buffer| {
        let pts = buffer.pts().unwrap();
        assert_eq!(pts.nseconds() % FRAME.nseconds(), 0, "{pts}");
        pts / FRAME
    };
    output.iter().map(frame).collect()
}

/// A unit with a timestamp in frames.
fn input(data: &[u8], pts: Option<u64>, duration: Option<gst::ClockTime>) -> gst::Buffer {
    let mut input = buffer(data);
    let input_ref = input.get_mut().unwrap();
    input_ref.set_pts(pts.map(|index| FRAME * index));
    input_ref.set_duration(duration);
    input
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
    common::play(&pipeline);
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
    let ms = gst::ClockTime::from_mseconds;
    // The frame rate gives 40 ms for a picture.
    let decode = |units: &[Vec<u8>], times: &[Option<u64>]| {
        let mut harness = decoder(1);
        for (unit, time) in units.iter().zip(times) {
            let mut input = buffer(unit);
            input.get_mut().unwrap().set_pts(time.map(ms));
            harness.push(input).unwrap();
        }
        harness.push_event(gst::event::Eos::new());
        let output = pull_all(&mut harness);
        let times = output.iter().map(|buffer| buffer.pts().unwrap().mseconds());
        times.collect::<Vec<_>>()
    };
    let in_order = units("syn-frame-sef-families-64x64.ivf");
    let times = [Some(0), Some(5), None, Some(47)];
    assert_eq!(decode(&in_order, &times), [0, 5, 45, 47]);
    let repeated = [Some(0), Some(5), Some(5), Some(47)];
    assert_eq!(decode(&in_order, &repeated), [0, 5, 5, 47]);

    // With a variable rate, the caps have the shortest duration for a unit without its own one.
    let caps = format!("{UNITS},framerate=0/1,max-framerate=25/1");
    let mut harness = harness("splotdec frame-delay=1", &caps);
    let durations = [Some(80), Some(20), None, None];
    for (index, (unit, duration)) in in_order.iter().zip(durations).enumerate() {
        let mut input = buffer(unit);
        let input_ref = input.get_mut().unwrap();
        input_ref.set_pts((index == 0).then_some(gst::ClockTime::ZERO));
        input_ref.set_duration(duration.map(ms));
        harness.push(input).unwrap();
    }
    let times: Vec<_> = pull_all(&mut harness).iter().map(|b| b.pts()).collect();
    assert_eq!(times, [0, 80, 100, 140].map(|time| Some(ms(time))));

    // The decoder shows the pictures of this stream in another order than it gets them.
    let reordered = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    let mut times = vec![None; reordered.len()];
    let mut expected = Vec::new();
    for (index, (unit, _)) in (0..).zip(reference(&reordered)) {
        let time = index * index + 3 * index;
        times[usize::try_from(unit).unwrap()] = Some(time);
        expected.push(time);
    }
    assert_eq!(decode(&reordered, &times), expected);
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
        assert_eq!(latency(&harness), FRAME * expected);
    }

    // With a variable rate, the units have the durations and the caps have the shortest one.
    let caps = format!("{UNITS},framerate=0/1,max-framerate=60/1");
    let mut harness = harness("splotdec threads=4 frame-delay=3", &caps);
    let mut unit = timed_buffer(&units[0], 0);
    unit.get_mut().unwrap().set_duration(FRAME * 2);
    harness.push(unit).unwrap();
    harness.push_event(gst::event::Eos::new());
    assert!(harness.try_pull().is_some());
    assert_eq!(latency(&harness), FRAME * 4);

    // The decoder shows the first picture after four more units. They are in records of three, and
    // the latest record arrived three units after the first one.
    let units = common::units("syn-frame-olk-leading-ra-64x64.ivf");
    let mut harness = decoder(1);
    for (index, unit) in (0..).zip(units.iter().chain(&units[..1])) {
        let pts = (index % 3 == 0).then_some(index);
        harness.push(input(unit, pts, None)).unwrap();
    }
    assert_eq!(frames(&pull_all(&mut harness)), [0]);
    assert_eq!(latency(&harness), FRAME * 3);
}

#[test]
fn a_full_queue_waits_for_the_oldest_unit() {
    let units = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    let expected = reference(&units);
    // The largest number of units without a picture after each push.
    let held = |frame_delay| {
        let mut harness = decoder(frame_delay);
        let (mut shown, mut held) = (0, 0);
        for (index, unit) in (0..).zip(&units) {
            harness.push(timed_buffer(unit, index)).unwrap();
            shown += pull_all(&mut harness).len();
            held = held.max(usize::try_from(index).unwrap() + 1 - shown);
        }
        harness.push_event(gst::event::Eos::new());
        assert_eq!(shown + pull_all(&mut harness).len(), expected.len());
        held
    };
    // Without a queue, only the display order delays a picture. Otherwise the decoder works on
    // `frame_delay` units, and as many wait for it.
    let reordered = held(1);
    for frame_delay in [2, 4] {
        let limit = reordered + 2 * frame_delay as usize;
        assert!(held(frame_delay) <= limit, "frame delay {frame_delay}");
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
fn the_times_continue_after_a_damaged_unit() {
    let units = units("syn-2seq-crop-intra-64x64.obu");
    let mut damaged = units[0].clone();
    let end = damaged.len() - 1;
    damaged[end / 2..end].fill(0xff);
    // Units without timestamps, and a record with one timestamp on its first unit.
    for start in [None, Some(25)] {
        let mut harness = decoder(1);
        let inputs = [&units[0], &units[1], &damaged, &units[0], &units[1]];
        for (index, unit) in inputs.into_iter().enumerate() {
            let pts = start.filter(|_| index == 0);
            harness.push(input(unit, pts, None)).unwrap();
        }
        harness.push_event(gst::event::Eos::new());
        let start = start.unwrap_or_default();
        let expected = [0, 1, 2, 3].map(|index| start + index);
        assert_eq!(frames(&pull_all(&mut harness)), expected);
    }

    // The random access point after the damage is the second unit of its record. The decoder
    // discards the first one, which has the timestamp.
    for (is_automatic, expected) in [(false, 1), (true, 2)] {
        let mut harness = common::harness(
            &format!(
                "splotdec threads=4 frame-delay=1 automatic-request-sync-points={is_automatic}"
            ),
            &format!("{UNITS},framerate=25/1"),
        );
        for (unit, pts, is_delta) in [
            (&units[0], Some(0), false),
            (&damaged, Some(1), false),
            (&units[1], Some(5), true),
            (&units[0], None, false),
            (&units[1], None, false),
            (&units[0], Some(9), false),
        ] {
            let mut input = input(unit, pts, None);
            if is_delta {
                let input = input.get_mut().unwrap();
                input.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
            harness.push(input).unwrap();
        }
        assert_eq!(frames(&pull_all(&mut harness)), [0, 5, 6, 9]);
        assert_eq!(requests(&mut harness), expected);
    }
}

#[test]
fn a_discarded_unit_gives_its_record_the_timestamp() {
    // With this property, the base class discards the units up to a random access point also at
    // the start, after a flush and after a gap. The first unit of the record has the timestamp.
    let units = units("syn-2seq-crop-intra-64x64.obu");
    for (before, pts, dts) in [
        ("start", Some(5), None),
        ("start", None, Some(5)),
        ("start", Some(5), Some(3)),
        ("flush", Some(5), None),
        ("gap", Some(5), None),
    ] {
        let mut harness = common::harness(
            "splotdec threads=4 frame-delay=1 automatic-request-sync-points=true",
            &format!("{UNITS},framerate=25/1"),
        );
        if before != "start" {
            harness.push(input(&units[0], Some(0), None)).unwrap();
            pull_all(&mut harness);
        }
        match before {
            "flush" => {
                harness.push_event(gst::event::FlushStart::new());
                harness.push_event(gst::event::FlushStop::new(true));
                harness.push_event(segment(gst::ClockTime::ZERO));
            }
            "gap" => {
                let gap = gst::event::Gap::builder(FRAME)
                    .gap_flags(gst::GapFlags::DATA)
                    .build();
                harness.push_event(gap);
            }
            _ => {}
        }
        let mut discarded = input(&units[1], pts, None);
        let discarded_ref = discarded.get_mut().unwrap();
        discarded_ref.set_dts(dts.map(|dts| FRAME * dts));
        discarded_ref.set_flags(gst::BufferFlags::DELTA_UNIT);
        harness.push(discarded).unwrap();
        harness.push(input(&units[0], None, None)).unwrap();
        harness.push(input(&units[1], None, None)).unwrap();
        assert_eq!(
            frames(&pull_all(&mut harness)),
            [5, 6],
            "{before} {pts:?} {dts:?}"
        );
    }

    // The picture before the gap comes out after it and already has the time of the record.
    let units = common::units("syn-scaled-random-420-10bit-200x150-q200.ivf");
    let mut harness = common::harness(
        "splotdec threads=4 frame-delay=1 automatic-request-sync-points=true",
        &format!("{UNITS},framerate=25/1"),
    );
    let delta = |unit, pts| {
        let mut delta = input(unit, pts, None);
        let delta_ref = delta.get_mut().unwrap();
        delta_ref.set_flags(gst::BufferFlags::DELTA_UNIT);
        delta
    };
    harness.push(input(&units[0], Some(0), None)).unwrap();
    harness.push(delta(&units[1], None)).unwrap();
    let gap = gst::event::Gap::builder(FRAME).gap_flags(gst::GapFlags::DATA);
    harness.push_event(gap.build());
    harness.push(delta(&units[2], Some(1))).unwrap();
    harness.push(input(&units[0], None, None)).unwrap();
    harness.push(input(&units[0], None, None)).unwrap();
    assert_eq!(frames(&pull_all(&mut harness)), [0, 1, 2, 3]);
}

#[test]
fn a_probe_of_the_application_can_change_the_timestamps() {
    let units = units("syn-2seq-crop-intra-64x64.obu");
    let subtract = |_: &gst::Pad, info: &mut gst::PadProbeInfo| {
        let buffer = info.buffer_mut().unwrap().make_mut();
        buffer.set_pts(buffer.pts().map(|pts| pts - FRAME * 100));
        gst::PadProbeReturn::Ok
    };
    // The base class discards the first unit of the record.
    let pipeline = launch(&format!(
        "appsrc name=source format=time caps={UNITS},framerate=25/1 \
         ! splotdec name=decoder automatic-request-sync-points=true ! appsink name=sink"
    ));
    let pad = pipeline.by_name("decoder").unwrap().static_pad("sink");
    pad.unwrap()
        .add_probe(gst::PadProbeType::BUFFER, subtract)
        .unwrap();
    let source = pipeline.by_name("source").unwrap();
    let source = source.downcast::<gst_app::AppSrc>().unwrap();
    let mut discarded = input(&units[1], Some(105), None);
    let discarded_ref = discarded.get_mut().unwrap();
    discarded_ref.set_flags(gst::BufferFlags::DELTA_UNIT);
    source.push_buffer(discarded).unwrap();
    source.push_buffer(input(&units[0], None, None)).unwrap();
    source.push_buffer(input(&units[1], None, None)).unwrap();
    source.end_of_stream().unwrap();
    common::play(&pipeline);
    let samples = samples(&pipeline, &appsink(&pipeline, "sink"));
    let output = samples.iter().map(|sample| sample.buffer().unwrap());
    let output: Vec<_> = output.map(gst::BufferRef::to_owned).collect();
    assert_eq!(frames(&output), [5, 6]);
    pipeline.set_state(gst::State::Null).unwrap();

    // This probe comes after the caps.
    let caps = format!("{UNITS},framerate=25/1");
    let mut harness = harness("splotdec name=decoder frame-delay=1", &caps);
    let bin = harness.element().unwrap().downcast::<gst::Bin>().unwrap();
    let pad = bin.by_name("decoder").unwrap().static_pad("sink").unwrap();
    pad.add_probe(gst::PadProbeType::BUFFER, subtract).unwrap();
    for pts in [Some(100), None, None, Some(103), None] {
        harness.push(input(&units[0], pts, None)).unwrap();
    }
    assert_eq!(frames(&pull_all(&mut harness)), [0, 1, 2, 3, 4]);
}

/// The number of keyframe requests that went upstream.
fn requests(harness: &mut Harness) -> usize {
    let events = std::iter::from_fn(|| harness.try_pull_upstream_event());
    events
        .filter(|event| gst_video::ForceKeyUnitEvent::is(event))
        .count()
}

#[test]
fn damage_after_a_picture_gives_one_keyframe_request() {
    // The first layer of the unit is complete before the damage in the last one. The pictures
    // are the ones before the complete stream starts again.
    for (name, damaged, bytes, expected, pictures) in [
        ("syn-msdo-two-streams-10bit.obu", 0, 1, 1, 1),
        // The next unit is a random access point of the first layer only, and the decoder
        // continues with that layer.
        ("syn-xlayer-independent-reset-8bit.obu", 1, 20, 2, 5),
    ] {
        let complete = units(name);
        let mut units = complete.clone();
        let end = units[damaged].len();
        for byte in &mut units[damaged][end - bytes..] {
            *byte ^= 0xff;
        }
        let units: Vec<_> = units.into_iter().chain(complete.clone()).collect();
        let mut parser = harness("splotparse", UNITS);
        for unit in &units {
            parser.push(buffer(unit)).unwrap();
        }
        let flags = pull_all(&mut parser)
            .into_iter()
            .map(|parsed| parsed.flags());
        let mut harness = decoder(1);
        let mut requested = Vec::new();
        for ((index, unit), flags) in (0..).zip(&units).zip(flags) {
            let mut input = timed_buffer(unit, index);
            input
                .get_mut()
                .unwrap()
                .set_flags(flags & gst::BufferFlags::DELTA_UNIT);
            harness.push(input).unwrap();
            requested.extend(std::iter::repeat_n(index, requests(&mut harness)));
        }
        assert_eq!(requested, [expected], "{name}");
        let output = pull_all(&mut harness).len();
        assert_eq!(output, pictures + reference(&complete).len(), "{name}");
    }
}

#[test]
fn a_flush_or_a_new_stream_ends_the_wait_for_a_random_access_point() {
    let complete = units("syn-xlayer-independent-reset-8bit.obu");
    let mut damaged = complete[1].clone();
    let end = damaged.len();
    for byte in &mut damaged[end - 20..] {
        *byte ^= 0xff;
    }
    for (between, expected) in [
        ("nothing", (1, 0)),
        ("flush", (0, 2)),
        ("stream start", (0, 2)),
        ("segment done", (0, 2)),
    ] {
        let mut harness = decoder(1);
        harness.push(timed_buffer(&complete[0], 0)).unwrap();
        harness.push(timed_buffer(&damaged, 1)).unwrap();
        match between {
            "flush" => {
                harness.push_event(gst::event::FlushStart::new());
                harness.push_event(gst::event::FlushStop::new(true));
            }
            "stream start" => _ = harness.push_event(gst::event::StreamStart::new("next")),
            "segment done" => {
                _ = harness.push_event(gst::event::SegmentDone::new(gst::ClockTime::NONE));
            }
            _ => {}
        }
        harness.push_event(segment(gst::ClockTime::ZERO));
        pull_all(&mut harness);
        let mut next = timed_buffer(&complete[0], 2);
        let next_ref = next.get_mut().unwrap();
        next_ref.set_flags(gst::BufferFlags::DELTA_UNIT);
        harness.push(next).unwrap();
        let pictures = pull_all(&mut harness).len();
        assert_eq!((requests(&mut harness), pictures), expected, "{between}");
    }
}

#[test]
fn the_units_up_to_a_random_access_point_count_as_one_error() {
    // Without DELTA_UNIT flags, each unit gets to the decoder, and only the first one is a random
    // access point. GStreamer 1.20 stops after 10 errors.
    let mut units = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    let end = units[1].len();
    for byte in &mut units[1][end / 2..] {
        *byte ^= 0xff;
    }
    let caps = format!("{UNITS},framerate=25/1");
    // With `max-errors=0`, the first error stops the stream. The decoder can find the damage some
    // units later.
    for (max_errors, is_stopped) in [(1, false), (0, true)] {
        let description = format!("splotdec threads=4 frame-delay=1 max-errors={max_errors}");
        let mut harness = harness(&description, &caps);
        let mut results = (0..).zip(&units).map(|(index, unit)| {
            let result = harness.push(timed_buffer(unit, index));
            assert!(matches!(result, Ok(_) | Err(gst::FlowError::Error)));
            result
        });
        let is_error = results.any(|result| result.is_err());
        assert_eq!(is_error, is_stopped, "max-errors {max_errors}");
    }
}

#[test]
fn an_own_timestamp_can_repeat_the_start_of_the_segment() {
    let one = units("syn-2seq-crop-intra-64x64.obu");
    let one = one[0].as_slice();
    let both = units("syn-msdo-two-streams-10bit.obu");
    let both = both[0].as_slice();
    let (first, second) = (&*without(9, both), &*without(2, both));
    let frame = Some(FRAME);
    for (rate, inputs, expected) in [
        // Without a frame rate and a duration, a picture at the start has no time.
        (
            "",
            vec![(one, None, None), (one, None, None), (one, Some(0), frame)],
            vec![None, None, Some(0)],
        ),
        // The duration of the first unit gives the time of the second one, but not of the others.
        (
            "",
            vec![
                (one, None, frame),
                (one, None, None),
                (one, None, None),
                (one, None, None),
            ],
            vec![Some(0), Some(1), None, None],
        ),
        // All layers of a unit have a time, or none has.
        (
            "",
            vec![(second, None, frame), (both, None, None)],
            vec![Some(0), None, None],
        ),
        (
            "",
            vec![(both, None, frame), (first, None, None), (both, None, None)],
            vec![Some(0), Some(0), Some(1), None, None],
        ),
        // The second unit has the time of the third one, but another layer.
        (
            "",
            vec![
                (both, None, frame),
                (second, None, None),
                (first, None, None),
            ],
            vec![Some(0), Some(0), Some(1), None],
        ),
        (
            ",framerate=25/1",
            vec![
                (one, None, None),
                (one, Some(0), None),
                (one, Some(1), None),
            ],
            vec![Some(0), Some(0), Some(1)],
        ),
        // Each layer starts in a unit without a timestamp.
        (
            "",
            vec![
                (first, None, None),
                (second, None, frame),
                (both, Some(0), frame),
                (both, Some(1), frame),
            ],
            vec![None, Some(0), Some(0), Some(0), Some(1), Some(1)],
        ),
    ] {
        let caps = format!("{UNITS}{rate}");
        let mut harness = common::harness("splotdec threads=4 frame-delay=1", &caps);
        for (unit, pts, duration) in inputs {
            harness.push(input(unit, pts, duration)).unwrap();
        }
        harness.push_event(gst::event::Eos::new());
        let output = pull_all(&mut harness);
        let times: Vec<_> = output.iter().map(|b| b.pts()).collect();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|index: Option<u64>| index.map(|index| FRAME * index))
            .collect();
        assert_eq!(times, expected);
    }
}

#[test]
fn a_start_in_the_middle_waits_for_a_random_access_point() {
    let units = units("syn-scaled-random-420-10bit-200x150-q200.ivf");
    let pictures = reference(&units).len();
    let mut harness = decoder(1);
    for (index, unit) in (0..).zip(units[1..].iter().chain(&units)) {
        harness.push(timed_buffer(unit, index)).unwrap();
    }
    harness.push_event(gst::event::Eos::new());
    assert_eq!(pull_all(&mut harness).len(), pictures);
    let mut messages = messages(&harness)
        .into_iter()
        .map(|message| message.type_());
    assert!(messages.any(|message| message == gst::MessageType::Warning));
}

#[test]
fn a_still_picture_goes_out_before_the_next_unit() {
    let units = units("syn-frame-sef-families-64x64.ivf");
    let mut harness = decoder(4);
    harness.push(timed_buffer(&units[0], 0)).unwrap();
    harness.push(timed_buffer(&units[1], 1)).unwrap();
    harness.push_event(gst_video::StillFrameEvent::builder(true).build());
    assert_eq!(pull_all(&mut harness).len(), 2);
    harness.push(timed_buffer(&units[2], 2)).unwrap();
    harness.push(timed_buffer(&units[3], 3)).unwrap();
    harness.push_event(gst::event::Eos::new());
    assert_eq!(pull_all(&mut harness).len(), 2);
}

#[test]
fn a_full_range_stays_without_other_colors() {
    for (code_points, full_range, expected) in [
        // The matrix is the one that GStreamer assumes for this size.
        ((2, 2), true, "1:4:0:0"),
        ((1, 1), false, "2:4:5:1"),
        ((2, 2), false, ""),
    ] {
        let mut config = Config::new(64, 64);
        config.content.color_primaries = code_points.0;
        config.content.transfer_characteristics = code_points.1;
        config.content.full_range = full_range;
        let planes = [vec![100; 64 * 64], vec![128; 32 * 32], vec![128; 32 * 32]];
        let mut encoder = Encoder::new(config.clone()).unwrap();
        encoder
            .send_frame(SourceFrame::new(&config, 0, planes).unwrap())
            .unwrap();
        encoder.flush().unwrap();
        let packet = encoder.receive_packet().unwrap().unwrap();
        let mut harness = decoder(1);
        harness.push(buffer(&packet.data)).unwrap();
        harness.push_event(gst::event::Eos::new());
        let caps = harness.sinkpad().unwrap().current_caps().unwrap();
        let color = caps
            .structure(0)
            .unwrap()
            .get::<&str>("colorimetry")
            .unwrap_or_default();
        assert_eq!(color, expected);
    }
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

fn segment(start: gst::ClockTime) -> gst::Event {
    let mut segment = gst::FormattedSegment::<gst::ClockTime>::new();
    segment.set_start(start);
    gst::event::Segment::new(&segment)
}

fn latency(harness: &Harness) -> gst::ClockTime {
    let mut query = gst::query::Latency::new();
    let pad = harness.element().unwrap().static_pad("src").unwrap();
    assert!(pad.query(&mut query));
    query.result().1
}

#[test]
fn a_refused_picture_does_not_discard_the_gap() {
    let mut harness = decoder(4);
    let units = units("syn-frame-sef-families-64x64.ivf");
    harness.push(timed_buffer(&units[0], 0)).unwrap();
    let pad = harness.sinkpad().unwrap();
    pad.add_probe(gst::PadProbeType::BUFFER, |_, info| {
        info.take_buffer();
        info.flow_res = Err(gst::FlowError::Error);
        gst::PadProbeReturn::Handled
    })
    .unwrap();
    assert!(harness.push_event(gst::event::Gap::new(FRAME, FRAME)));
    let mut events = std::iter::from_fn(|| harness.try_pull_event());
    assert!(events.any(|event| event.type_() == gst::EventType::Gap));
}

#[test]
fn a_gap_does_not_move_an_old_timestamp_into_a_new_segment() {
    let units = units("syn-scaled-random-420-10bit-200x150-q200.ivf");
    for delay in [1, 4] {
        // A missing unit makes the base class discard the next delta unit.
        for discarded in [None, Some(2), Some(4)] {
            let automatic = discarded.is_some();
            let mut harness = harness(
                &format!(
                    "splotdec threads=4 frame-delay={delay} automatic-request-sync-points={automatic}"
                ),
                &format!("{UNITS},framerate=25/1"),
            );
            let (send, receive) = std::sync::mpsc::channel();
            let mask = gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM;
            harness
                .sinkpad()
                .unwrap()
                .add_probe(mask, move |_, info| {
                    let item = match info.event().map(|event| event.view()) {
                        Some(gst::EventView::Segment(event)) => {
                            let segment = event.segment().downcast_ref::<gst::ClockTime>().unwrap();
                            format!("segment {}", segment.start().unwrap() / FRAME)
                        }
                        Some(gst::EventView::Gap(_)) => "gap".into(),
                        None => info
                            .buffer()
                            .unwrap()
                            .pts()
                            .map_or_else(|| "none".into(), |pts| (pts / FRAME).to_string()),
                        _ => return gst::PadProbeReturn::Ok,
                    };
                    send.send(item).unwrap();
                    gst::PadProbeReturn::Ok
                })
                .unwrap();
            harness.push(timed_buffer(&units[0], 100)).unwrap();
            harness.push(timed_buffer(&units[1], 104)).unwrap();
            let start = if let Some(unit) = discarded {
                let time = if unit == 4 {
                    // Unit 1 stays in the decoder across two changes of segment.
                    assert!(harness.push_event(segment(FRAME * 50)));
                    harness.push(timed_buffer(&units[2], 52)).unwrap();
                    harness.push(timed_buffer(&units[3], 50)).unwrap();
                    51
                } else {
                    101
                };
                let gap = gst::event::Gap::builder(FRAME * time).gap_flags(gst::GapFlags::DATA);
                assert!(harness.push_event(gap.build()));
                assert!(harness.push_event(segment(FRAME * 25)));
                let mut delta = timed_buffer(&units[unit], 25);
                delta.make_mut().set_flags(gst::BufferFlags::DELTA_UNIT);
                harness.push(delta).unwrap();
                26
            } else {
                assert!(harness.push_event(segment(FRAME * 25)));
                assert!(harness.push_event(gst::event::Gap::new(FRAME * 25, FRAME)));
                25
            };
            for index in start..start + 3 {
                harness.push(timed_buffer(&units[0], index)).unwrap();
            }
            assert!(harness.push_event(gst::event::Eos::new()));
            let output: Vec<_> = receive.try_iter().collect();
            // Older versions forward a GAP immediately. Newer versions can queue it.
            let order = output.join(" ");
            let valid = match discarded {
                Some(4) => matches!(
                    order.as_str(),
                    "segment 0 100 segment 50 50 52 52 gap segment 25 26 27 28"
                        | "segment 0 100 segment 50 50 gap 52 52 segment 25 26 27 28"
                ),
                Some(_) => matches!(
                    order.as_str(),
                    "segment 0 100 104 gap segment 25 26 27 28"
                        | "segment 0 100 gap 104 segment 25 26 27 28"
                ),
                None => matches!(
                    order.as_str(),
                    "segment 0 100 104 segment 25 gap 25 26 27"
                        | "segment 0 100 segment 25 gap none 25 26 27"
                ),
            };
            assert!(valid, "delay {delay}, discarded {discarded:?}: {order}");
        }
    }
}

#[test]
fn a_new_segment_starts_new_timestamps() {
    let units = units("syn-frame-sef-families-64x64.ivf");
    for frame_delay in [1, 3, 4] {
        let mut harness = decoder(frame_delay);
        for (index, unit) in (50..).zip(&units) {
            harness.push(timed_buffer(unit, index)).unwrap();
        }
        harness.push_event(segment(gst::ClockTime::ZERO));
        harness.push(timed_buffer(&units[0], 10)).unwrap();
        harness.push_event(segment(gst::ClockTime::ZERO));
        for (index, unit) in (0..).zip(&units) {
            harness.push(timed_buffer(unit, index)).unwrap();
        }
        harness.push_event(gst::event::Eos::new());
        let output = pull_all(&mut harness);
        let times: Vec<_> = output.iter().map(|buffer| buffer.pts()).collect();
        let expected = [50, 51, 52, 53, 10, 0, 1, 2, 3].map(|index| Some(FRAME * index));
        assert_eq!(times, expected, "frame delay {frame_delay}");
    }

    // The decoder holds the picture of the first segment, which has no timestamp. The second
    // layer of a unit has no frame of the base class, which could give the time.
    for (name, layers) in [
        ("syn-frame-sef-families-64x64.ivf", 1),
        ("syn-msdo-two-streams-10bit.obu", 2),
    ] {
        let units = common::units(name);
        let mut harness = decoder(3);
        harness.push_event(segment(FRAME * 10));
        harness.push(buffer(&units[0])).unwrap();
        harness.push_event(segment(FRAME * 50));
        for unit in &units {
            harness.push(buffer(unit)).unwrap();
        }
        harness.push_event(gst::event::Eos::new());
        let output = pull_all(&mut harness);
        let mut times = frames(&output);
        // The decoder shows the layers in turns of several units.
        times.sort_unstable();
        let shown = std::iter::once(10).chain(50..).take(units.len() + 1);
        let expected: Vec<_> = shown
            .flat_map(|time| [time; 2].into_iter().take(layers))
            .collect();
        assert_eq!(times, expected, "{name}");
    }

    // A held picture comes after the pictures of two new segments.
    let units = common::units("syn-msdo-two-streams-10bit.obu");
    let mut harness = decoder(1);
    harness.push(timed_buffer(&units[0], 125)).unwrap();
    harness.push(timed_buffer(&units[1], 126)).unwrap();
    harness.push_event(segment(FRAME * 25));
    harness.push(timed_buffer(&units[2], 25)).unwrap();
    harness.push_event(segment(FRAME * 2));
    harness.push(timed_buffer(&units[3], 2)).unwrap();
    let output = pull_all(&mut harness);
    assert_eq!(frames(&output), [125, 125, 25, 25, 2, 2, 2, 2]);
}

#[test]
fn a_late_picture_has_a_time_of_the_new_segment() {
    // Without a frame rate, the new segment can have no time. The decoder shows the units 2, 3
    // and 4 of the second stream in the order 3, 4, 2, and then the late unit 1.
    let units = units("syn-msdo-two-streams-10bit.obu");
    let (frame, two) = (Some(FRAME), Some(FRAME * 2));
    let held = common::units("syn-scaled-random-420-10bit-200x150-q200.ivf");
    for (old, new, expected) in [
        (
            vec![(&units[0], Some(125), None), (&units[1], Some(126), None)],
            vec![(&units[0], None, None)],
            vec![Some(125), Some(125), Some(126), None, None, None],
        ),
        (
            vec![(&held[0], Some(125), None), (&held[1], Some(126), None)],
            vec![
                (&held[2], None, None),
                (&held[3], None, frame),
                (&held[4], None, frame),
            ],
            vec![Some(125), Some(25), Some(26), Some(27), Some(27)],
        ),
        (
            vec![(&held[0], None, None), (&held[1], None, None)],
            vec![
                (&held[2], Some(27), None),
                (&held[3], Some(25), None),
                (&held[4], Some(26), None),
            ],
            vec![None, Some(25), Some(26), Some(27), Some(27)],
        ),
        // The base class gives a time to a frame that has only a duration, and then no picture can
        // have an earlier one.
        (
            vec![
                (&held[0], Some(100), two),
                (&held[1], Some(108), two),
                (&held[2], Some(106), two),
                (&held[3], Some(102), two),
            ],
            vec![
                (&held[4], None, None),
                (&held[0], Some(26), None),
                (&held[0], Some(27), None),
            ],
            vec![Some(100), Some(102), None, None, None, Some(26), Some(27)],
        ),
        (
            vec![(&held[0], None, None), (&held[1], None, frame)],
            vec![(&held[2], None, None), (&held[3], None, None)],
            vec![None, None, None, None],
        ),
    ] {
        let mut harness = common::harness("splotdec threads=4 frame-delay=1", UNITS);
        for (unit, pts, duration) in old {
            harness.push(input(unit, pts, duration)).unwrap();
        }
        harness.push_event(segment(FRAME * 25));
        for (unit, pts, duration) in new {
            harness.push(input(unit, pts, duration)).unwrap();
        }
        harness.push_event(gst::event::Eos::new());
        let output = pull_all(&mut harness);
        let times: Vec<_> = output.iter().map(|b| b.pts()).collect();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|index: Option<u64>| index.map(|index| FRAME * index))
            .collect();
        assert_eq!(times, expected);
    }
}

#[test]
fn all_layers_have_the_time_of_their_unit() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let pictures = reference(&units);
    for start in [0, 2] {
        // Without timestamps, the frame rate gives the times from the start of the segment.
        let mut harness = decoder(1);
        harness.push_event(segment(FRAME * start));
        for unit in &units {
            harness.push(buffer(unit)).unwrap();
        }
        let output = pull_all(&mut harness);
        assert_eq!(output.len(), pictures.len());
        for (buffer, (unit, _)) in output.iter().zip(&pictures) {
            assert_eq!(buffer.pts(), Some(FRAME * (start + unit)));
            assert_eq!(buffer.duration(), Some(FRAME));
        }

        // The pictures before the segment go to no element.
        let mut harness = decoder(1);
        harness.push_event(segment(FRAME * start));
        for (index, unit) in (0..).zip(&units) {
            harness.push(timed_buffer(unit, index)).unwrap();
        }
        let times: Vec<_> = pull_all(&mut harness).iter().map(|b| b.pts()).collect();
        let expected = pictures.iter().map(|(unit, _)| *unit);
        let expected = expected.filter(|unit| *unit >= start);
        let expected: Vec<_> = expected.map(|unit| Some(FRAME * unit)).collect();
        assert_eq!(times, expected);
    }

    let mut harness = decoder(1);
    for unit in &units {
        harness.push(timed_buffer(unit, 3)).unwrap();
    }
    let output = pull_all(&mut harness);
    assert_eq!(output.len(), pictures.len());
    assert!(output.iter().all(|buffer| buffer.pts() == Some(FRAME * 3)));
}

/// `unit` without the OBUs of `layer`, which is in the second byte of the OBU header.
fn without(layer: u8, unit: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut rest = unit;
    while let [first, second, ..] = *rest {
        let (prefix, length) = match first {
            128.. => (2, usize::from(first & 127) | usize::from(second) << 7),
            _ => (1, usize::from(first)),
        };
        let (obu, next) = rest.split_at(prefix + length);
        if obu[prefix] >> 7 == 0 || obu[prefix + 1] & 31 != layer {
            output.extend_from_slice(obu);
        }
        rest = next;
    }
    output
}

#[test]
fn a_layer_that_returns_has_the_time_of_the_other_one() {
    let complete = units("syn-msdo-two-streams-10bit.obu");
    // The place of each unit of the stream in display order.
    let places = [0, 3, 1, 2, 4];
    // The decoder shows layer 2 first. Its first time after the gap is too early.
    for (layer, wrong) in [(9, 0), (2, 1)] {
        let mut units = complete.clone();
        for unit in &mut units[1..] {
            *unit = without(layer, unit);
        }
        units.extend(complete.clone());
        let pictures = reference(&units);
        assert_eq!(pictures.len(), 3 * complete.len() + 1);
        let mut harness = decoder(1);
        for unit in &units {
            harness.push(buffer(unit)).unwrap();
        }
        let output = pull_all(&mut harness);
        assert_eq!(output.len(), pictures.len());
        let times = output.iter().map(|buffer| buffer.pts().unwrap());
        let expected = pictures.iter().map(|(unit, _)| {
            let (start, unit) = (unit / 5 * 5, usize::try_from(unit % 5).unwrap());
            FRAME * (start + places[unit])
        });
        let times = times.zip(expected);
        assert_eq!(
            times.filter(|(time, expected)| time != expected).count(),
            wrong
        );
    }

    // Each layer has a picture of the first segment that comes after the start of the second one.
    let mut harness = decoder(1);
    for (unit, place) in complete[..2].iter().zip(places) {
        harness.push(timed_buffer(unit, 200 + place)).unwrap();
    }
    harness.push_event(segment(gst::ClockTime::ZERO));
    for (unit, place) in complete.iter().zip(places) {
        harness.push(timed_buffer(unit, place)).unwrap();
    }
    let output = pull_all(&mut harness);
    assert_eq!(
        frames(&output),
        [200, 200, 203, 0, 0, 0, 1, 1, 2, 3, 2, 3, 4, 4]
    );

    // The picture of the second unit comes between the ones of the second segment.
    for (is_timed, expected) in [
        (true, [200, 200, 1, 1, 2, 2, 2, 2, 4, 4]),
        (false, [0, 0, 0, 0, 1, 1, 1, 1, 2, 2]),
    ] {
        let mut harness = decoder(1);
        for (index, (unit, place)) in complete.iter().zip(places).enumerate() {
            if index == 2 {
                harness.push_event(segment(gst::ClockTime::ZERO));
            }
            let place = if index < 2 { 200 + place } else { place };
            let input = if is_timed {
                timed_buffer(unit, place)
            } else {
                buffer(unit)
            };
            harness.push(input).unwrap();
        }
        let output = pull_all(&mut harness);
        assert_eq!(frames(&output), expected, "timed: {is_timed}");
    }
}

#[test]
fn a_held_picture_of_one_layer_has_the_time_of_its_unit() {
    let complete = units("syn-msdo-two-streams-10bit.obu");
    let [first, second, ..] = &complete[..] else {
        unreachable!()
    };
    for (units, is_timed, expected) in [
        // The second layer shows a unit after the first layer showed the next one.
        (
            vec![
                first.clone(),
                without(9, first),
                second.clone(),
                first.clone(),
            ],
            false,
            &[0, 0, 1, 2, 3, 2, 3][..],
        ),
        // A held picture of the second layer comes after a later picture of the first layer.
        (
            vec![first.clone(), without(2, second), first.clone()],
            true,
            &[0, 0, 2, 1, 2],
        ),
    ] {
        let mut harness = decoder(1);
        for (index, unit) in (0..).zip(&units) {
            let input = if is_timed {
                timed_buffer(unit, index)
            } else {
                buffer(unit)
            };
            harness.push(input).unwrap();
        }
        let output = pull_all(&mut harness);
        assert_eq!(frames(&output), expected, "timed: {is_timed}");
    }
}

#[test]
fn the_pictures_in_work_keep_the_properties_of_the_old_caps() {
    let units = units("syn-frame-sef-families-64x64.ivf");
    let pipeline = launch(
        "appsrc name=src format=time ! splotdec frame-delay=4 ! appsink name=sink sync=false",
    );
    let source = pipeline.by_name("src").unwrap();
    let source = source.downcast::<gst_app::AppSrc>().unwrap();
    common::play(&pipeline);
    for (repetition, rate) in [(0, 25), (1, 50)] {
        let caps = format!("{UNITS},framerate={rate}/1,pixel-aspect-ratio={rate}/24");
        let caps = caps.parse().unwrap();
        for (index, unit) in (repetition * 4..).zip(&units) {
            let buffer = timed_buffer(unit, index);
            let sample = gst::Sample::builder().buffer(&buffer).caps(&caps).build();
            source.push_sample(&sample).unwrap();
        }
    }
    source.end_of_stream().unwrap();
    let samples = samples(&pipeline, &appsink(&pipeline, "sink"));
    pipeline.set_state(gst::State::Null).unwrap();
    let rates = samples.iter().map(|sample| {
        let info = VideoInfo::from_caps(sample.caps().unwrap()).unwrap();
        (info.fps(), info.par())
    });
    let properties = |rate| (gst::Fraction::new(rate, 1), gst::Fraction::new(rate, 24));
    let expected = [[properties(25); 4], [properties(50); 4]].concat();
    assert_eq!(rates.collect::<Vec<_>>(), expected);
}

#[test]
fn refused_pictures_do_not_come_with_the_new_caps() {
    let units = units("syn-frame-sef-families-64x64.ivf");
    let mut harness = decoder(4);
    for (index, unit) in (0..).zip(&units) {
        harness.push(timed_buffer(unit, index)).unwrap();
    }
    pull_all(&mut harness);
    let pad = harness.sinkpad().unwrap();
    pad.set_active(false).unwrap();
    let caps = format!("{UNITS},framerate=50/1").parse().unwrap();
    harness.push_event(gst::event::Caps::new(&caps));
    pad.set_active(true).unwrap();
    for (index, unit) in (4..).zip(&units) {
        harness.push(timed_buffer(unit, index)).unwrap();
    }
    harness.push_event(gst::event::Eos::new());
    let times: Vec<_> = pull_all(&mut harness).iter().map(|b| b.pts()).collect();
    assert_eq!(times, [4, 5, 6, 7].map(|index| Some(FRAME * index)));
}

#[test]
fn the_latency_starts_again_and_needs_no_frame_rate() {
    let unit = &units("syn-frame-sef-families-64x64.ivf")[0];
    let pipeline = launch(&format!(
        "appsrc name=src format=time caps={UNITS} ! splotdec name=dec ! appsink name=sink sync=false"
    ));
    let source = pipeline.by_name("src").unwrap();
    let source = source.downcast::<gst_app::AppSrc>().unwrap();
    let decoder = pipeline.by_name("dec").unwrap();
    // The decoder assumes 30 pictures in a second.
    for (frame_delay, expected) in [(4u32, 99), (1, 0)] {
        decoder.set_property("frame-delay", frame_delay);
        common::play(&pipeline);
        source.push_buffer(buffer(unit)).unwrap();
        source.end_of_stream().unwrap();
        samples(&pipeline, &appsink(&pipeline, "sink"));
        let decoder = decoder.downcast_ref::<gst_video::VideoDecoder>().unwrap();
        assert_eq!(decoder.latency().0.mseconds(), expected);
        pipeline.set_state(gst::State::Null).unwrap();
    }
}

#[test]
fn a_flush_of_the_output_is_not_an_error() {
    let unit = &units("syn-frame-sef-families-64x64.ivf")[0];
    let mut harness = decoder(1);
    let pad = harness.element().unwrap().static_pad("src").unwrap();
    pad.set_active(false).unwrap();
    assert_eq!(
        harness.push(timed_buffer(unit, 0)),
        Err(gst::FlowError::Flushing)
    );
}

#[test]
fn output_caps_that_do_not_match_are_an_error() {
    for caps in ["video/x-raw,format=RGB", "video/x-raw,width=100"] {
        let pipeline = launch(&format!(
            "appsrc name=src format=time caps={UNITS} ! splotdec ! capsfilter name=caps ! fakesink"
        ));
        let filter = pipeline.by_name("caps").unwrap();
        filter.set_property("caps", caps.parse::<gst::Caps>().unwrap());
        let source = pipeline.by_name("src").unwrap();
        let source = source.downcast::<gst_app::AppSrc>().unwrap();
        common::play(&pipeline);
        for unit in units("syn-frame-sef-families-64x64.ivf") {
            let _ = source.push_buffer(buffer(&unit));
        }
        let _ = source.end_of_stream();
        let bus = pipeline.bus().unwrap();
        let types = [gst::MessageType::Error, gst::MessageType::Eos];
        let end = bus.timed_pop_filtered(60 * gst::ClockTime::SECOND, &types);
        assert_eq!(end.unwrap().type_(), gst::MessageType::Error, "{caps}");
        pipeline.set_state(gst::State::Null).unwrap();
    }
}

/// Input memory that shows whether something still uses it.
struct Tracked(std::sync::Arc<Vec<u8>>);

impl AsRef<[u8]> for Tracked {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[test]
fn held_pictures_delay_decoding_and_do_not_block_a_flush_or_a_stop() {
    let units = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    let expected = reference(&units);
    let pipeline = launch(&format!(
        "appsrc name=src format=time caps={UNITS} ! splotdec name=decoder frame-delay=4 \
         ! appsink name=sink sync=false enable-last-sample=false"
    ));
    let sink = appsink(&pipeline, "sink");
    let input = pipeline.by_name("decoder").unwrap();
    let input = input.static_pad("sink").unwrap().downgrade();
    let is_interrupted = std::sync::Arc::new(AtomicBool::new(false));
    let interrupts = is_interrupted.clone();
    // The sink always offers the same pool of two pictures.
    let pool = OnceLock::new();
    let pad = sink.static_pad("sink").unwrap();
    pad.add_probe(gst::PadProbeType::QUERY_DOWNSTREAM, move |_, info| {
        let Some(gst::QueryViewMut::Allocation(query)) = info.query_mut().map(|q| q.view_mut())
        else {
            return gst::PadProbeReturn::Ok;
        };
        let caps = query.get_owned().0.unwrap();
        let size = u32::try_from(VideoInfo::from_caps(&caps).unwrap().size()).unwrap();
        let pool = pool.get_or_init(|| {
            let pool = gst_video::VideoBufferPool::new();
            let mut config = pool.config();
            config.set_params(Some(&caps), size, 2, 2);
            pool.set_config(config).unwrap();
            pool
        });
        query.add_allocation_pool(Some(pool), size, 2, 2);
        if interrupts.load(Ordering::SeqCst) {
            let input = input.upgrade().unwrap();
            input.send_event(gst::event::FlushStart::new());
            interrupts.store(false, Ordering::SeqCst);
        }
        gst::PadProbeReturn::Handled
    });
    let source = pipeline.by_name("src").unwrap();
    let source = source.downcast::<gst_app::AppSrc>().unwrap();
    let send = || {
        for unit in &units {
            source.push_buffer(buffer(unit)).unwrap();
        }
    };
    let start = || {
        send();
        let held = [(); 2].map(|()| common::sample(&pipeline, &sink));
        assert!(sink.try_pull_sample(FRAME * 8).is_none());
        held
    };
    common::play(&pipeline);
    let mut held = std::collections::VecDeque::from(start());
    source.end_of_stream().unwrap();
    for (_, picture) in &expected[2..] {
        let oldest = held.pop_front();
        std::thread::spawn(move || drop(oldest)).join().unwrap();
        held.push_back(common::sample(&pipeline, &sink));
        assert!(sample_shown(&held[1]) == *picture);
    }
    drop(held);
    pipeline.set_state(gst::State::Null).unwrap();

    for is_flush in [true, false] {
        common::play(&pipeline);
        let held = start();
        if is_flush {
            let pad = source.static_pad("src").unwrap();
            common::within("the flush", move || {
                pad.push_event(gst::event::FlushStart::new());
                pad.push_event(gst::event::FlushStop::new(true));
            });
        } else {
            let pipeline = pipeline.clone();
            common::within("the stop", move || pipeline.set_state(gst::State::Null)).unwrap();
        }
        for (sample, (_, picture)) in held.iter().zip(&expected) {
            assert!(sample_shown(sample) == *picture);
        }
        pipeline.set_state(gst::State::Null).unwrap();
        if !is_flush {
            // A flush starts while the decoder gets a pool without a free picture.
            is_interrupted.store(true, Ordering::SeqCst);
            common::play(&pipeline);
            send();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while is_interrupted.load(Ordering::SeqCst) {
                // The bus keeps the error until the wait ends.
                let is_late = std::time::Instant::now() >= end;
                assert!(!is_late, "no query: {:?}", common::error(&pipeline));
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let pad = source.static_pad("src").unwrap();
            common::within("the end of the flush", move || {
                pad.push_event(gst::event::FlushStop::new(true));
            });
            let pipeline = pipeline.clone();
            common::within("the stop", move || pipeline.set_state(gst::State::Null)).unwrap();
        }
    }
}

#[test]
fn damage_releases_the_input_when_a_picture_is_refused() {
    let units = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    let mut harness = decoder(8);
    let inputs = units[..3].iter().cloned().map(std::sync::Arc::new);
    let inputs: Vec<_> = inputs.collect();
    for input in &inputs {
        let buffer = gst::Buffer::from_slice(Tracked(input.clone()));
        harness.push(buffer).unwrap();
    }
    harness.sinkpad().unwrap().set_active(false).unwrap();
    for _ in 0..2 {
        let _ = harness.push(timed_buffer(&[1, 8, 1, 0xff], 99));
        // The next push finds the error and the pictures before it.
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    for input in &inputs {
        assert_eq!(std::sync::Arc::strong_count(input), 1);
    }

    // The picture of the first layer is complete before the damage in the second one.
    let mut unit = common::units("syn-mlayer2-crossref-8bit.obu").remove(0);
    let last = unit.len() - 1;
    unit[last] ^= 0xff;
    for (is_active, result) in [
        (true, Ok(gst::FlowSuccess::Ok)),
        (false, Err(gst::FlowError::Flushing)),
    ] {
        let mut harness = decoder(1);
        harness.sinkpad().unwrap().set_active(is_active).unwrap();
        assert_eq!(harness.push(timed_buffer(&unit, 0)), result);
        assert_eq!(pull_all(&mut harness).len(), usize::from(is_active));
    }
}

#[test]
fn no_end_of_decoding_keeps_input_or_invalidates_output() {
    let units = units("syn-tip-422-optflow-10bit-132x100-q160.ivf");
    let expected = reference(&units);
    for end in ["eos", "flush", "stop", "downstream", "damage"] {
        let mut harness = decoder(4);
        let inputs: Vec<_> = units.iter().cloned().map(std::sync::Arc::new).collect();
        for (index, input) in (0..).zip(&inputs) {
            let mut buffer = gst::Buffer::from_slice(Tracked(input.clone()));
            buffer.get_mut().unwrap().set_pts(FRAME * index);
            harness.push(buffer).unwrap();
        }
        match end {
            "eos" => _ = harness.push_event(gst::event::Eos::new()),
            "flush" => {
                harness.push_event(gst::event::FlushStart::new());
                harness.push_event(gst::event::FlushStop::new(true));
            }
            "downstream" => {
                harness.sinkpad().unwrap().set_active(false).unwrap();
                harness.push_event(gst::event::Eos::new());
            }
            "damage" => {
                harness.push(timed_buffer(&[1, 8, 1, 0xff], 99)).unwrap();
                harness.push_event(gst::event::Eos::new());
            }
            _ => {}
        }
        let output = pull_samples(&mut harness);
        let element = harness.element().unwrap();
        if end == "stop" {
            element.set_state(gst::State::Null).unwrap();
        }
        for (index, input) in inputs.iter().enumerate() {
            assert_eq!(
                std::sync::Arc::strong_count(input),
                1,
                "{end}, unit {index}"
            );
        }
        element.set_state(gst::State::Null).unwrap();
        drop((harness, element));
        // The pictures stay valid without the decoder.
        for ((buffer, info), (_, expected)) in output.iter().zip(&expected) {
            assert!(common::picture::shown(buffer, info) == *expected, "{end}");
        }
        assert!(end != "eos" || output.len() == expected.len());
    }
}
