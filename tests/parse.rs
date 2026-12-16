// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotparse` gives the units of the standalone parser for each division of the input.

#![cfg(feature = "parser")]
#![allow(clippy::unwrap_used, clippy::case_sensitive_file_extension_comparisons)]

mod common;

use common::{
    BYTE_STREAM, FIXTURES, UNITS, appsink, buffer, bytes, filesrc, launch, messages, path,
    pull_all, samples, timed_buffer, units,
};
use gst::prelude::*;
use gst_check::Harness;
use splot_parser::Parser;
use splot_parser::splot_core::span::ByteOffset;

fn harness(caps: &str) -> Harness {
    common::harness("splotparse", caps)
}

fn output(harness: &mut Harness) -> Vec<Vec<u8>> {
    pull_all(harness).iter().map(|b| bytes(b)).collect()
}

#[test]
fn each_chunk_size_gives_the_same_units() {
    for name in FIXTURES {
        let units = units(name);
        let stream = units.concat();
        let sizes = (1..=64).chain([100, 1000, stream.len() - 1, stream.len()]);
        for size in sizes.filter(|&size| size <= stream.len()) {
            let mut harness = harness(BYTE_STREAM);
            for chunk in stream.chunks(size) {
                harness.push(buffer(chunk)).unwrap();
            }
            harness.push_event(gst::event::Eos::new());
            assert!(
                output(&mut harness) == units,
                "{name} in chunks of {size} bytes"
            );
        }
    }
}

#[test]
fn each_split_of_a_small_stream_gives_the_same_units() {
    let units = units("syn-2seq-crop-intra-64x64.obu");
    let stream = units.concat();
    for split in 1..stream.len() {
        let mut harness = harness(BYTE_STREAM);
        harness.push(buffer(&stream[..split])).unwrap();
        harness.push(buffer(&stream[split..])).unwrap();
        harness.push_event(gst::event::Eos::new());
        assert_eq!(output(&mut harness), units, "split at {split}");
    }
}

#[test]
fn an_aligned_unit_goes_out_before_the_next_input() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let mut harness = harness(UNITS);
    for (index, unit) in (0..).zip(&units) {
        let input = timed_buffer(unit, index);
        harness.push(input.clone()).unwrap();
        let output = harness.try_pull().unwrap();
        assert_eq!(bytes(&output), *unit);
        assert_eq!(output.pts(), input.pts());
        // An older base class removes the duration before the element gets the buffer.
        if gst::version() >= (1, 28, 0, 0) {
            assert_eq!(output.duration(), input.duration());
        }
    }
    harness.push_event(gst::event::Eos::new());
    assert!(harness.try_pull().is_none());
}

#[test]
fn a_restart_does_not_invent_decoding_timestamps() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let mut harness = harness(UNITS);
    for _ in 0..2 {
        harness.push(timed_buffer(&units[0], 1)).unwrap();
        let output = harness.try_pull().unwrap();
        assert!(output.pts().is_some());
        assert_eq!(output.dts(), None);
        let element = harness.element().unwrap();
        element.set_state(gst::State::Null).unwrap();
        harness.play();
        harness.set_src_caps_str(UNITS);
    }
}

#[test]
fn aligned_input_with_several_units_is_split_and_keeps_one_timestamp() {
    let units = units("syn-2seq-crop-intra-64x64.obu");
    let mut harness = harness(UNITS);
    harness.push(timed_buffer(&units.concat(), 3)).unwrap();
    let output = pull_all(&mut harness);
    assert_eq!(output.iter().map(|b| bytes(b)).collect::<Vec<_>>(), units);
    assert_eq!(output[0].pts(), Some(120 * gst::ClockTime::MSECOND));
    assert_eq!(output[1].pts(), None);
}

#[test]
fn unknown_timing_stays_unknown() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let mut harness = harness(UNITS);
    for unit in &units {
        harness.push(buffer(unit)).unwrap();
    }
    for output in pull_all(&mut harness) {
        assert_eq!((output.pts(), output.duration()), (None, None));
    }
    let caps = harness.sinkpad().unwrap().current_caps().unwrap();
    assert!(!caps.structure(0).unwrap().has_field("framerate"));
}

#[test]
fn only_random_access_points_are_sync_points() {
    for name in FIXTURES {
        let units = units(name);
        let mut harness = harness(UNITS);
        let mut parser = Parser::new();
        for unit in &units {
            harness.push(buffer(unit)).unwrap();
            for obu in parser.obus(unit, ByteOffset::new(0)) {
                obu.unwrap();
            }
            let access = parser.end_temporal_unit().random_access;
            let is_sync =
                !access.is_empty() && access.iter().all(|a| a.is_sufficient() == Some(true));
            let is_delta = harness
                .pull()
                .unwrap()
                .flags()
                .contains(gst::BufferFlags::DELTA_UNIT);
            assert_eq!(is_delta, !is_sync, "{name}");
        }
    }
}

#[test]
fn caps_describe_the_stream_and_change_only_with_it() {
    let sequence = units("syn-2seq-crop-intra-64x64.obu");
    let mut harness = harness(&format!("{UNITS},framerate=25/1"));
    let mut seen = Vec::new();
    for unit in [&sequence[0], &sequence[0], &sequence[1], &sequence[1]] {
        harness.push(buffer(unit)).unwrap();
    }
    while let Some(event) = harness.try_pull_event() {
        if let gst::EventView::Caps(caps) = event.view() {
            seen.push(caps.caps().to_string());
        }
    }
    let caps = |size| {
        format!(
            "video/x-av2,stream-format=annexb,alignment=tu,framerate=25/1,parsed=true,\
             width={size},height={size},bit-depth-luma=(uint)8,chroma-format=(string)4:2:0,\
             bit-depth-chroma=(uint)8"
        )
        .parse::<gst::Caps>()
        .unwrap()
        .to_string()
    };
    assert_eq!(seen, [caps(64), caps(60)]);
}

#[test]
fn layers_with_different_sizes_have_no_common_size() {
    let mut harness = harness(UNITS);
    harness
        .push(buffer(&units("syn-msdo-two-streams-10bit.obu")[0]))
        .unwrap();
    let caps = harness.sinkpad().unwrap().current_caps().unwrap();
    assert!(!caps.structure(0).unwrap().has_field("width"), "{caps}");
}

#[test]
fn a_truncated_tail_gives_a_warning_and_no_output() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let stream = units.concat();
    let mut harness = harness(BYTE_STREAM);
    harness.push(buffer(&stream[..stream.len() - 1])).unwrap();
    assert!(harness.push_event(gst::event::Eos::new()));
    assert_eq!(output(&mut harness), units[..units.len() - 1]);
    let warnings = messages(&harness);
    assert!(
        warnings
            .iter()
            .any(|m| matches!(m.view(), gst::MessageView::Warning(_)))
    );
    assert!(
        harness
            .sinkpad()
            .unwrap()
            .sticky_event::<gst::event::Eos>(0)
            .is_some()
    );
}

#[test]
fn malformed_input_stops_the_stream() {
    let unit = &units("syn-mlayer2-crossref-8bit.obu")[0];
    let bad_length = [&unit[..], &[0x80; 9]].concat();
    let too_large = [&unit[..], &[0xff, 0xff, 0xff, 0xff, 0x0f, 0x10]].concat();
    for (caps, input) in [
        (BYTE_STREAM, &bad_length),
        (BYTE_STREAM, &too_large),
        (UNITS, &unit[..unit.len() - 1].to_vec()),
    ] {
        let mut harness = harness(caps);
        assert_eq!(harness.push(buffer(input)), Err(gst::FlowError::Error));
        assert!(harness.try_pull().is_none());
        assert!(
            messages(&harness)
                .iter()
                .any(|m| matches!(m.view(), gst::MessageView::Error(_)))
        );
    }
}

#[test]
fn a_flush_discards_the_partial_unit() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let stream = units.concat();
    for partial in [1, 2, 3, 40, units[0].len() + 1] {
        let mut harness = harness(BYTE_STREAM);
        harness.push(buffer(&stream[..partial])).unwrap();
        harness.push_event(gst::event::FlushStart::new());
        harness.push_event(gst::event::FlushStop::new(true));
        let segment = gst::FormattedSegment::<gst::format::Bytes>::new();
        harness.push_event(gst::event::Segment::new(&segment));
        output(&mut harness);
        harness.push(buffer(&stream)).unwrap();
        harness.push_event(gst::event::Eos::new());
        assert_eq!(output(&mut harness), units, "after {partial} bytes");
    }
}

#[test]
fn a_discontinuity_ends_the_unit_before_it() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let mut harness = harness(BYTE_STREAM);
    harness.push(buffer(&units[0])).unwrap();
    harness.push(buffer(&units[1][..10])).unwrap();
    let mut next = buffer(&units.concat());
    next.get_mut().unwrap().set_flags(gst::BufferFlags::DISCONT);
    harness.push(next).unwrap();
    harness.push_event(gst::event::Eos::new());
    let expected = [&units[..1], &units].concat();
    assert_eq!(output(&mut harness), expected);
}

#[test]
fn a_timed_source_gets_the_seek() {
    let mut harness = harness(UNITS);
    let unit = &units("syn-crop-intra-64x64-q80.ivf")[0];
    harness.push(timed_buffer(unit, 0)).unwrap();
    while harness.try_pull_upstream_event().is_some() {}
    harness.push_upstream_event(gst::event::Seek::new(
        1.0,
        gst::SeekFlags::FLUSH,
        gst::SeekType::Set,
        gst::ClockTime::SECOND,
        gst::SeekType::None,
        gst::ClockTime::NONE,
    ));
    let event = harness.try_pull_upstream_event().unwrap();
    assert_eq!(event.type_(), gst::EventType::Seek);
}

#[test]
fn a_file_gives_the_same_units_again_after_a_seek_to_the_start() {
    for name in FIXTURES.iter().filter(|name| name.ends_with(".obu")) {
        let pipeline = launch(&format!(
            "{} blocksize=100 ! splotparse ! appsink name=sink sync=false",
            filesrc(&path(name))
        ));
        let sink = appsink(&pipeline, "sink");
        let read = || {
            samples(&pipeline, &sink)
                .iter()
                .map(|sample| bytes(sample.buffer().unwrap()))
                .collect::<Vec<_>>()
        };
        pipeline.set_state(gst::State::Playing).unwrap();
        assert_eq!(read(), units(name), "{name}");
        let seek = |time| pipeline.seek_simple(gst::SeekFlags::FLUSH, time);
        assert!(seek(gst::ClockTime::SECOND).is_err());
        seek(gst::ClockTime::ZERO).unwrap();
        assert_eq!(read(), units(name), "{name} after the seek");
        pipeline.set_state(gst::State::Null).unwrap();
    }
}
