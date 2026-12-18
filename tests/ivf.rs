// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotivfparse` gives the records of an IVF file with their timestamps.

#![cfg(feature = "parser")]
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::{
    BYTE_STREAM, appsink, buffer, bytes, collect, filesrc, harness, launch, messages, path,
    pull_all, samples, units,
};
use gst::prelude::*;
use splot_encode::ivf::IvfWriter;
use splot_encode::{Config, Encoder, Preset, SourceFrame};
use splot_parser::UnitReader;

const IVF: &str = "video/x-av2-ivf";
const BRIDGE: &str = "syn-bridge-celu-64x64.ivf";
const OLK: &str = "syn-frame-olk-leading-ra-64x64.ivf";

type Record = (u64, Vec<u8>);

fn ivf(fourcc: [u8; 4], time_base: (u32, u32), count: u32, records: &[Record]) -> Vec<u8> {
    let mut file = b"DKIF\0\0\x20\0".to_vec();
    file.extend_from_slice(&fourcc);
    file.extend_from_slice(&[64, 0, 64, 0]);
    for field in [time_base.1, time_base.0, count, 0] {
        file.extend_from_slice(&field.to_le_bytes());
    }
    for (pts, payload) in records {
        file.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
        file.extend_from_slice(&pts.to_le_bytes());
        file.extend_from_slice(payload);
    }
    file
}

/// One record for each unit of a fixture, in coding order.
fn records(name: &str) -> Vec<Record> {
    (0..).zip(units(name)).collect()
}

/// The element behind a source that gives bytes.
fn ivfparse() -> gst_check::Harness {
    let mut harness = harness("splotivfparse", IVF);
    let segment = gst::FormattedSegment::<gst::format::Bytes>::new();
    assert!(harness.push_event(gst::event::Segment::new(&segment)));
    harness
}

/// The output of the element for `file` in pieces of `piece` bytes, and its messages.
fn read(file: &[u8], piece: usize) -> (Vec<gst::Buffer>, Vec<gst::Message>) {
    let mut harness = ivfparse();
    for piece in file.chunks(piece) {
        if harness.push(buffer(piece)).is_err() {
            break;
        }
    }
    harness.push_event(gst::event::Eos::new());
    (pull_all(&mut harness), messages(&harness))
}

fn count(messages: &[gst::Message], kind: gst::MessageType) -> usize {
    messages
        .iter()
        .filter(|message| message.type_() == kind)
        .count()
}

/// The units and timestamps of a file.
fn play(name: &str) -> Vec<(Option<gst::ClockTime>, Vec<u8>)> {
    let source = filesrc(&path(name));
    collect(&format!("{source} ! splotivfparse ! splotparse"))
        .iter()
        .map(|sample| {
            let buffer = sample.buffer().unwrap();
            (buffer.pts(), bytes(buffer))
        })
        .collect()
}

#[test]
fn records_keep_their_bytes_and_timestamps() {
    let records = records(OLK);
    // 30000 / 1001 pictures in a second.
    let file = ivf(*b"AV02", (1001, 30_000), 0, &records);
    for piece in [1, 7, 100, file.len()] {
        let (output, messages) = read(&file, piece);
        assert_eq!(count(&messages, gst::MessageType::Error), 0);
        assert_eq!(output.len(), records.len());
        let mut position = 32;
        for (buffer, (pts, payload)) in output.iter().zip(&records) {
            assert_eq!(bytes(buffer), *payload);
            assert_eq!(buffer.offset(), position + 12);
            position += 12 + payload.len() as u64;
            let expected = gst::ClockTime::from_nseconds(pts * 1_001_000_000_000 / 30_000);
            assert_eq!(buffer.pts(), Some(expected));
            assert_eq!(buffer.duration(), None);
        }
        let is_delta = |buffer: &gst::Buffer| buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
        assert!(!is_delta(&output[0]));
        assert!(output.iter().any(is_delta));
    }
}

#[test]
fn repeated_and_large_timestamps_stay_unchanged() {
    let units = units(OLK);
    let second = 1_000_000_000;
    for (time_base, times, expected) in [
        (
            (1, 25),
            [0, 1, 1, 2],
            [0, 40_000_000, 40_000_000, 80_000_000],
        ),
        (
            (4_000_000_000, 4_000_000_000),
            [0, 1, 4_000_000_000, 5_000_000_000],
            [0, second, 4_000_000_000 * second, 5_000_000_000 * second],
        ),
    ] {
        let records: Vec<_> = times.into_iter().zip(units.iter().cloned()).collect();
        let (output, _) = read(&ivf(*b"AV02", time_base, 0, &records), 1000);
        let times: Vec<_> = output.iter().map(|buffer| buffer.pts().unwrap()).collect();
        assert_eq!(times, expected.map(gst::ClockTime::from_nseconds));
    }
}

#[test]
fn the_next_header_replaces_the_duration() {
    let mut harness = ivfparse();
    let pad = harness.element().unwrap().static_pad("src").unwrap();
    for (count, expected) in [(250, Some(10)), (0, None)] {
        let file = ivf(*b"AV02", (1, 25), count, &records(OLK));
        harness.push(buffer(&file)).unwrap();
        let expected = expected.map(gst::ClockTime::from_seconds);
        assert_eq!(pad.query_duration::<gst::ClockTime>(), expected);
    }
}

#[test]
fn a_file_of_the_splot_encoder_keeps_its_packets() {
    let mut config = Config::new(64, 64);
    config.preset = Preset::new(10).unwrap();
    config.frame_rate = (25, 1);
    let mut encoder = Encoder::new(config.clone()).unwrap();
    for index in 0..20 {
        let luma = (0..64 * 64).map(|sample| (sample + index * 7) % 200);
        let planes = [luma.collect(), vec![128; 32 * 32], vec![128; 32 * 32]];
        let frame = SourceFrame::new(&config, index.into(), planes).unwrap();
        encoder.send_frame(frame).unwrap();
    }
    encoder.flush().unwrap();
    let mut writer = IvfWriter::new(Vec::new(), &config).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = encoder.receive_packet().unwrap() {
        writer.write_packet(&packet).unwrap();
        packets.push(packet);
    }
    let (output, _) = read(&writer.finish().unwrap(), 1000);
    assert_eq!((output.len(), packets.len()), (20, 20));
    for (buffer, packet) in output.iter().zip(&packets) {
        assert_eq!(bytes(buffer), packet.data);
        let time = packet.pts * 40 * gst::ClockTime::MSECOND;
        assert_eq!(buffer.pts(), Some(time));
        let mut parser = harness("splotparse", BYTE_STREAM);
        parser.push(common::buffer(&bytes(buffer))).unwrap();
        parser.push_event(gst::event::Eos::new());
        assert_eq!(pull_all(&mut parser).len(), 1);
    }
}

#[test]
fn a_flush_discards_the_partial_record() {
    let records = records(OLK);
    let file = ivf(*b"AV02", (1, 25), 0, &records);
    let mut harness = ivfparse();
    // The last record declares 100 MiB.
    let large = [&file[..], &(100u32 << 20).to_le_bytes(), &[0; 8]].concat();
    harness.push(buffer(&large)).unwrap();
    assert_eq!(pull_all(&mut harness).len(), records.len());
    harness.push_event(gst::event::FlushStart::new());
    harness.push_event(gst::event::FlushStop::new(true));
    let segment = gst::FormattedSegment::<gst::format::Bytes>::new();
    harness.push_event(gst::event::Segment::new(&segment));
    pull_all(&mut harness);
    harness.push(buffer(&file)).unwrap();
    assert_eq!(pull_all(&mut harness).len(), records.len());
}

#[test]
fn caps_have_the_header_fields() {
    let cases = [
        ((1, 25), ",framerate=25/1"),
        ((1001, 30_000), ",framerate=30000/1001"),
        ((2, 1999), ",framerate=1999/2"),
        // The units of a clock are not a frame rate.
        ((1, 1000), ""),
        ((1, 90_000), ""),
        ((0, 25), ""),
        ((1, 0), ""),
    ];
    for (time_base, expected) in cases {
        let file = ivf(*b"AV02", time_base, 0, &records(OLK));
        let mut harness = ivfparse();
        harness.push(buffer(&file)).unwrap();
        let caps = harness.sinkpad().unwrap().current_caps().unwrap();
        let expected = format!("{BYTE_STREAM},width=64,height=64{expected}");
        let expected: gst::Caps = expected.parse().unwrap();
        assert!(caps.is_equal_fixed(&expected), "{time_base:?}: {caps}");
        let has_time = time_base.0 > 0 && time_base.1 > 0;
        assert_eq!(harness.pull().unwrap().pts().is_some(), has_time);
    }
}

#[test]
fn one_record_with_two_units_has_one_timestamp() {
    let file = std::fs::read(path(BRIDGE)).unwrap();
    assert_eq!(read(&file, file.len()).0.len(), 1);
    let units = units(BRIDGE);
    assert_eq!(units.len(), 2);

    let output = play(BRIDGE);
    assert_eq!(output.len(), 2);
    assert_eq!(output[0], (Some(gst::ClockTime::ZERO), units[0].clone()));
    assert_eq!(output[1], (None, units[1].clone()));
}

#[test]
fn units_are_the_ones_of_the_standalone_reader() {
    for name in common::FIXTURES
        .into_iter()
        .filter(|name| name.ends_with("ivf"))
    {
        let mut reader = UnitReader::new(std::fs::File::open(path(name)).unwrap());
        let mut expected = Vec::new();
        while let Some(unit) = reader.next_unit().unwrap() {
            expected.push(unit.bytes.to_vec());
        }
        let output = play(name);
        let output: Vec<_> = output.into_iter().map(|(_, unit)| unit).collect();
        assert_eq!(output, expected, "{name}");
    }
}

#[test]
fn damaged_files_give_the_complete_records() {
    let records = records(OLK);
    let file = ivf(*b"AV02", (1, 25), 1, &records);
    let last = records.last().unwrap().1.len();
    for (cut, expected, warnings) in [
        (0, records.len(), 0),
        (1, records.len() - 1, 1),
        (last, records.len() - 1, 1),
        (last + 5, records.len() - 1, 1),
        (last + 12, records.len() - 1, 0),
    ] {
        let (output, messages) = read(&file[..file.len() - cut], 50);
        assert_eq!(output.len(), expected, "{cut}");
        assert_eq!(
            count(&messages, gst::MessageType::Warning),
            warnings,
            "{cut}"
        );
        assert_eq!(count(&messages, gst::MessageType::Error), 0, "{cut}");
    }

    let mut oversized = file.clone();
    oversized[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
    let (output, messages) = read(&oversized, 50);
    assert_eq!(output.len(), 0);
    assert!(count(&messages, gst::MessageType::Error) > 0);

    let mut empty = records.clone();
    empty.insert(1, (1, Vec::new()));
    let (output, messages) = read(&ivf(*b"AV02", (1, 25), 1, &empty), 50);
    assert_eq!(output.len(), records.len());
    assert_eq!(count(&messages, gst::MessageType::Warning), 0);
}

#[test]
fn other_files_are_an_error() {
    let records = records(OLK);
    let file = ivf(*b"AV02", (1, 25), 0, &records);
    let mut short_header = file.clone();
    short_header[6] = 12;
    let files = [
        ivf(*b"VP80", (1, 25), 0, &records),
        ivf(*b"VP90", (1, 25), 0, &records),
        ivf(*b"AV01", (1, 25), 0, &records),
        ivf(*b"\0\0\0\0", (1, 25), 0, &records),
        short_header,
        file[..20].to_vec(),
        records[0].1.clone(),
    ];
    for file in files {
        let (output, messages) = read(&file, file.len());
        assert_eq!(output.len(), 0);
        assert!(count(&messages, gst::MessageType::Error) > 0);
    }
}

#[test]
fn files_without_a_duration_are_seekable() {
    let directory = std::env::temp_dir().join(format!("gstsplot-count-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let location = directory.join("count.ivf");
    for (time_base, count) in [((1, 25), 0), ((1, 1000), 4), ((1, 25), 4)] {
        std::fs::write(&location, ivf(*b"AV02", time_base, count, &records(OLK))).unwrap();
        let pipeline = launch(&format!(
            "{} ! splotivfparse ! appsink name=sink sync=false max-buffers=1",
            filesrc(&location)
        ));
        common::play(&pipeline);
        assert!(!samples(&pipeline, &appsink(&pipeline, "sink")).is_empty());
        let mut query = gst::query::Seeking::new(gst::Format::Time);
        assert!(pipeline.query(&mut query));
        assert!(query.result().0, "{time_base:?}, {count} pictures");
        pipeline.set_state(gst::State::Null).unwrap();
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn a_seek_starts_at_a_keyframe_before_the_target() {
    // The header has a wrong picture count. The base class of GStreamer 1.28 keeps no index for
    // a file below 4096 bytes, and then each seek starts at the first record.
    let sequence = records(OLK);
    let length = u64::try_from(sequence.len()).unwrap();
    let mut records = Vec::new();
    for repeat in 0..30 {
        let shifted = sequence.iter().cloned();
        records.extend(shifted.map(|(pts, payload)| (pts + repeat * length, payload)));
    }
    let directory = std::env::temp_dir().join(format!("gstsplot-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let location = directory.join("seek.ivf");
    std::fs::write(&location, ivf(*b"AV02", (1, 1), 1, &records)).unwrap();

    let pipeline = launch(&format!(
        "{} ! splotivfparse ! splotparse ! appsink name=sink sync=false max-buffers=1",
        filesrc(&location)
    ));
    let sink = appsink(&pipeline, "sink");
    common::play(&pipeline);
    let rest = || {
        samples(&pipeline, &sink)
            .iter()
            .map(|sample| bytes(sample.buffer().unwrap()))
            .collect::<Vec<_>>()
    };
    let all = rest();
    assert_eq!(all.len(), records.len());
    // The picture count of the header.
    let duration = pipeline.query_duration::<gst::ClockTime>();
    assert_eq!(duration, Some(gst::ClockTime::SECOND));

    let targets = [
        (2 * length + 1, 2 * sequence.len()),
        (0, 0),
        (3 * length, 3 * sequence.len()),
        (length - 1, 0),
        (40 * length, 29 * sequence.len()),
    ];
    for flags in [
        gst::SeekFlags::FLUSH,
        gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
    ] {
        for (target, first) in targets {
            let target = gst::ClockTime::from_seconds(target);
            pipeline.seek_simple(flags, target).unwrap();
            let output = rest();
            assert_eq!(output.len(), all.len() - first, "{target}");
            assert!(output == all[first..], "{target}");
        }
    }
    let reverse = pipeline.seek(
        -1.0,
        gst::SeekFlags::FLUSH,
        gst::SeekType::Set,
        gst::ClockTime::ZERO,
        gst::SeekType::Set,
        gst::ClockTime::from_seconds(length),
    );
    assert!(reverse.is_err());
    pipeline.set_state(gst::State::Null).unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}
