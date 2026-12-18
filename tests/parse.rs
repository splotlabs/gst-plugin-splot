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
use splot_parser::splot_core::span::ByteOffset;
use splot_parser::splot_core::types::ObuType;
use splot_parser::{Obus, Parser};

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
        let has_duration = gst::version() >= (1, 28, 0, 0);
        assert_eq!(output.duration(), input.duration().filter(|_| has_duration));
        let is_delta = output.flags().contains(gst::BufferFlags::DELTA_UNIT);
        assert_eq!(is_delta, index > 0);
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
    let mut input = timed_buffer(&units.concat(), 3);
    input
        .get_mut()
        .unwrap()
        .set_dts(100 * gst::ClockTime::MSECOND);
    let mut input_dts = input.dts();
    harness.push(input).unwrap();
    let output = pull_all(&mut harness);
    assert_eq!(output.iter().map(|b| bytes(b)).collect::<Vec<_>>(), units);
    assert_eq!(output[0].pts(), Some(120 * gst::ClockTime::MSECOND));
    assert_eq!(output[1].pts(), None);
    for buffer in &output {
        assert_eq!(buffer.dts(), input_dts.take());
        assert_eq!(buffer.duration(), None);
    }
}

#[test]
fn a_repeated_timestamp_does_not_change() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let mut harness = harness(UNITS);
    for index in [1, 1, 2] {
        harness.push(timed_buffer(&units[0], index)).unwrap();
    }
    let time = |index: u64| Some(index * 40 * gst::ClockTime::MSECOND);
    let output: Vec<_> = pull_all(&mut harness).iter().map(|b| b.pts()).collect();
    assert_eq!([output[0], output[2]], [time(1), time(2)]);
    // The base class removes a timestamp that is equal to the one before it.
    assert!([None, time(1)].contains(&output[1]));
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
fn monochrome_video_has_no_chroma_bit_depth() {
    let unit = &units("syn-masked-mono-128x96-q150.ivf")[0];
    let mut harness = harness(&format!("{UNITS},bit-depth-chroma=(uint)8"));
    harness.push(buffer(unit)).unwrap();
    let caps = harness.sinkpad().unwrap().current_caps().unwrap();
    let structure = caps.structure(0).unwrap();
    assert_eq!(structure.get("chroma-format"), Ok("4:0:0"));
    assert!(!structure.has_field("bit-depth-chroma"));
}

#[test]
fn a_discontinuity_keeps_the_description_of_the_stream() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let types = |unit: &[u8]| {
        let obus = Obus::new(unit, ByteOffset::new(0));
        obus.map(|obu| obu.unwrap().header.obu_type)
            .collect::<Vec<_>>()
    };
    assert!(types(&units[0]).contains(&ObuType::SequenceHeader));
    assert!(!types(&units[1]).contains(&ObuType::SequenceHeader));
    let mut harness = harness(UNITS);
    harness.push(buffer(&units[0])).unwrap();
    let caps = harness.sinkpad().unwrap().current_caps();
    let mut next = buffer(&units[1]);
    next.get_mut().unwrap().set_flags(gst::BufferFlags::DISCONT);
    harness.push(next).unwrap();
    assert_eq!(harness.sinkpad().unwrap().current_caps(), caps);
    assert!(caps.unwrap().structure(0).unwrap().has_field("width"));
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
fn no_interruption_changes_the_next_stream() {
    let first = units("syn-mlayer2-crossref-8bit.obu");
    let stream = first.concat();
    // The second unit declares an OBU of 100 MiB.
    let large = [&first[0][..], &[1, 8, 0x80, 0x80, 0x80, 0x32, 0x10]].concat();
    let next = units("syn-2seq-crop-intra-64x64.obu");
    let partials = [1, 2, 3, 40, first[0].len() + 1].map(|length| &stream[..length]);
    for partial in partials.into_iter().chain([&large[..]]) {
        for interruption in ["flush", "segment", "discontinuity"] {
            let mut harness = harness(BYTE_STREAM);
            harness.push(buffer(partial)).unwrap();
            if interruption == "flush" {
                harness.push_event(gst::event::FlushStart::new());
                harness.push_event(gst::event::FlushStop::new(true));
            }
            let mut input = buffer(&next.concat());
            if interruption == "discontinuity" {
                let input = input.get_mut().unwrap();
                input.set_flags(gst::BufferFlags::DISCONT);
            } else {
                let segment = gst::FormattedSegment::<gst::ClockTime>::new();
                harness.push_event(gst::event::Segment::new(&segment));
            }
            harness.push(input).unwrap();
            let context = format!("{interruption} after {} bytes", partial.len());
            // Each unit goes out when the next one starts.
            let mut expected = next[..next.len() - 1].to_vec();
            let unit = match partial.len() {
                // A delimiter alone is a complete unit, but only the end of the stream shows it.
                2 if interruption != "flush" => &partial[..2],
                // The delimiter of the second unit shows that the first one is complete.
                length if length > first[0].len() + 1 => &first[0],
                // The last byte can belong to an incomplete OBU of the first unit.
                _ => &[],
            };
            if !unit.is_empty() {
                expected.insert(0, unit.to_vec());
            }
            assert_eq!(output(&mut harness), expected, "{context}");
            harness.push_event(gst::event::Eos::new());
            assert_eq!(output(&mut harness), next[next.len() - 1..], "{context}");
        }
    }
}

#[test]
fn the_last_unit_goes_out_before_the_next_stream() {
    let units = units("syn-mlayer2-crossref-8bit.obu");
    let mut harness = harness(&format!("{BYTE_STREAM},framerate=25/1"));
    harness.push(buffer(&units.concat())).unwrap();
    assert_eq!(output(&mut harness), units[..units.len() - 1]);
    harness.push_event(gst::event::StreamStart::new("next"));
    assert_eq!(output(&mut harness), units[units.len() - 1..]);
    let caps = harness.sinkpad().unwrap().current_caps().unwrap();
    let rate = caps.structure(0).unwrap().get("framerate");
    assert_eq!(rate, Ok(gst::Fraction::new(25, 1)));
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
    let names = FIXTURES.iter().filter(|name| name.ends_with(".obu"));
    // Without a queue, the parser pulls the data from the source.
    for (name, queue) in names.flat_map(|name| [(name, "! queue"), (name, "")]) {
        let pipeline = launch(&format!(
            "{} blocksize=100 {queue} ! splotparse ! appsink name=sink sync=false",
            filesrc(&path(name))
        ));
        let sink = appsink(&pipeline, "sink");
        let read = || {
            let mut position = 0;
            let unit = |sample: &gst::Sample| {
                let buffer = sample.buffer().unwrap();
                assert_eq!(buffer.offset(), position);
                position += buffer.size() as u64;
                bytes(buffer)
            };
            samples(&pipeline, &sink)
                .iter()
                .map(unit)
                .collect::<Vec<_>>()
        };
        common::play(&pipeline);
        assert_eq!(read(), units(name), "{name}");
        let seek = |time| pipeline.seek_simple(gst::SeekFlags::FLUSH, time);
        assert!(seek(gst::ClockTime::SECOND).is_err());
        seek(gst::ClockTime::ZERO).unwrap();
        assert_eq!(read(), units(name), "{name} after the seek");
        pipeline.set_state(gst::State::Null).unwrap();
    }
}
