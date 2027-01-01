// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotenc` gives the packets of the Rust encoder with the timing of the input.

#![cfg(feature = "encoder")]
#![allow(clippy::unwrap_used)]

mod common;

use common::{UNITS, bytes, harness, messages, pull_all};
use gst::prelude::*;
use gst_check::Harness;
use gst_video::{VideoFormat, VideoFrameFlags, VideoFrameRef, VideoInfo, VideoMeta};
use splot_encode::{
    BitDepth, ChromaSamplePosition, Config, ContentLightLevel, Encoder, MasteringDisplay, Packet,
    PixelFormat, Preset, RateControlMode, SourceFrame,
};
use std::sync::{Arc, Mutex};

const FRAME: gst::ClockTime = gst::ClockTime::from_mseconds(40);
/// The output order differs from the input order.
const REORDER: &str = "preset-overrides=implicit_output=1";

fn raw_caps(format: &str, width: u32, height: u32) -> String {
    format!(
        "video/x-raw,format={format},width={width},height={height},framerate=25/1,\
         colorimetry=bt709,chroma-site=mpeg2"
    )
}

fn encoder(properties: &str, caps: &str) -> Harness {
    harness(&format!("splotenc preset=10 {properties}"), caps)
}

/// A moving pattern in the layout of `info`, with `margin` unused samples and rows around the
/// visible part, and its packed planes.
fn picture(info: &VideoInfo, index: u64, margin: usize) -> (gst::Buffer, [Vec<u16>; 3]) {
    common::init();
    let shift = info.comp_depth(0) - 8;
    let sample_size = if shift == 0 { 1 } else { 2 };
    let is_packed = info.format() == VideoFormat::Gray10Le32;
    let mut data = Vec::new();
    let mut planes: [Vec<u16>; 3] = Default::default();
    let (mut offsets, mut strides) = (Vec::new(), Vec::new());
    for (plane, samples) in (0..).zip(&mut planes[..info.n_planes() as usize]) {
        let width = info.comp_width(plane) as usize;
        let height = info.comp_height(plane) as usize;
        let stride = if is_packed {
            (width.div_ceil(3) + margin) * 4
        } else {
            (width + margin) * sample_size
        };
        data.resize(data.len() + margin * stride, 0xff);
        offsets.push(data.len());
        strides.push(i32::try_from(stride).unwrap());
        for y in 0..height {
            let row: Vec<u16> = (0..width)
                .map(|x| {
                    let position = x as u64 * 3 + y as u64 * 5 + index * 7 + u64::from(plane) * 40;
                    (16 + u16::try_from(position % 200).unwrap()) << shift
                })
                .collect();
            let end = data.len() + stride;
            if is_packed {
                for group in row.chunks(3) {
                    let word = (0..).zip(group).fold(0xc000_0000, |word, (i, &sample)| {
                        word | u32::from(sample) << (10 * i)
                    });
                    data.extend_from_slice(&word.to_le_bytes());
                }
            } else {
                for sample in &row {
                    data.extend_from_slice(&sample.to_le_bytes()[..sample_size]);
                }
            }
            data.resize(end, 0xff);
            samples.extend(row);
        }
    }
    let mut buffer = gst::Buffer::from_mut_slice(data);
    let buffer_ref = buffer.get_mut().unwrap();
    buffer_ref.set_pts(FRAME * index);
    buffer_ref.set_duration(FRAME);
    VideoMeta::add_full(
        buffer_ref,
        VideoFrameFlags::empty(),
        info.format(),
        info.width(),
        info.height(),
        &offsets,
        &strides,
    )
    .unwrap();
    (buffer, planes)
}

/// The events and the packets of `harness` in the order in which they leave the element.
fn record(harness: &Harness) -> Arc<Mutex<Vec<String>>> {
    let order = Arc::new(Mutex::new(Vec::new()));
    let pad = harness.element().unwrap().static_pad("src").unwrap();
    let mask = gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM;
    let output = Arc::clone(&order);
    pad.add_probe(mask, move |_, info| {
        let entry = match &info.data {
            Some(gst::PadProbeData::Buffer(buffer)) => {
                format!("packet {}", buffer.pts().unwrap().mseconds() / 40)
            }
            Some(gst::PadProbeData::Event(event)) => match event.view() {
                gst::EventView::Caps(caps) => {
                    let width = caps.caps().structure(0).unwrap().get::<i32>("width");
                    format!("width {}", width.unwrap())
                }
                _ if gst_video::ForceKeyUnitEvent::is(event) => "key unit".to_owned(),
                _ => return gst::PadProbeReturn::Ok,
            },
            _ => return gst::PadProbeReturn::Ok,
        };
        output.lock().unwrap().push(entry);
        gst::PadProbeReturn::Ok
    })
    .unwrap();
    order
}

/// A copy of the picture without a `VideoMeta`.
fn default_layout(info: &VideoInfo, picture: &gst::Buffer) -> gst::Buffer {
    let mut output = gst::Buffer::with_size(info.size()).unwrap();
    {
        let output = output.get_mut().unwrap();
        output.set_pts(picture.pts());
        output.set_duration(picture.duration());
        let picture = VideoFrameRef::from_buffer_ref_readable(picture, info).unwrap();
        let mut output = VideoFrameRef::from_buffer_ref_writable(output, info).unwrap();
        picture.copy(&mut output).unwrap();
    }
    output
}

fn info(caps: &str) -> VideoInfo {
    common::init();
    VideoInfo::from_caps(&caps.parse::<gst::Caps>().unwrap()).unwrap()
}

/// The configuration of `splotenc preset=10` for [`raw_caps`].
fn config(width: u32, height: u32) -> Config {
    let mut config = Config::new(width, height);
    config.frame_rate = (25, 1);
    config.preset = Preset::new(10).unwrap();
    config.rate_control = RateControlMode::Crf { crf: 20 };
    config.content.color_primaries = 1;
    config.content.transfer_characteristics = 1;
    config.content.matrix_coefficients = 1;
    config.content.chroma_sample_position = Some(ChromaSamplePosition::Left);
    config.content.sample_aspect_ratio = Some((1, 1));
    config.content.timing_info = true;
    config
}

/// The packets of the Rust encoder. `key` is the picture that must be a keyframe.
fn reference(config: &Config, pictures: Vec<[Vec<u16>; 3]>, key: Option<u64>) -> Vec<Packet> {
    let mut encoder = Encoder::new(config.clone()).unwrap();
    for (index, planes) in (0..).zip(pictures) {
        let frame = SourceFrame::new(config, index, planes).unwrap();
        let frame = if key == Some(index) {
            frame.with_key_frame()
        } else {
            frame
        };
        encoder.send_frame(frame).unwrap();
    }
    encoder.flush().unwrap();
    std::iter::from_fn(|| encoder.receive_packet().unwrap()).collect()
}

/// The output of `harness` for `count` pictures up to the end of the stream.
fn encode(harness: &mut Harness, caps: &str, count: u64) -> Vec<gst::Buffer> {
    let info = info(caps);
    for index in 0..count {
        harness.push(picture(&info, index, 0).0).unwrap();
    }
    assert!(harness.push_event(gst::event::Eos::new()));
    pull_all(harness)
}

fn assert_same(output: &[gst::Buffer], packets: &[Packet]) {
    assert_eq!(output.len(), packets.len());
    for (buffer, packet) in output.iter().zip(packets) {
        assert!(bytes(buffer) == packet.data, "packet {}", packet.pts);
        assert_eq!(buffer.pts(), Some(FRAME * packet.pts));
        assert_eq!(buffer.dts(), buffer.pts());
        assert_eq!(buffer.duration(), Some(FRAME));
        let is_delta = buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
        assert_eq!(is_delta, !packet.random_access, "packet {}", packet.pts);
    }
}

/// The sizes of the pictures in `output`, after a check of the stream.
fn decoded_sizes(output: &[gst::Buffer]) -> Vec<(usize, usize)> {
    let stream: Vec<u8> = output.iter().flat_map(|buffer| bytes(buffer)).collect();
    let report = splot_validate::Validator::new(true).validate_bytes(&stream);
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);

    let mut decoder = splot_decode::Decoder::new(splot_decode::DecoderSettings::default()).unwrap();
    let mut sizes = Vec::new();
    for buffer in output {
        let props = splot_decode::DataProps::default();
        while decoder.send_data(&bytes(buffer), props).unwrap() == splot_decode::SendStatus::Full {
            // The decoder can take more units without a picture to show.
            if let Some(picture) = decoder.wait_picture().unwrap() {
                sizes.push((picture.width(), picture.height()));
            }
        }
    }
    decoder.drain();
    while let Some(picture) = decoder.wait_picture().unwrap() {
        sizes.push((picture.width(), picture.height()));
    }
    sizes
}

#[test]
fn packets_are_the_ones_of_the_rust_encoder() {
    let formats = [
        ("I420", BitDepth::Eight, PixelFormat::Yuv420),
        ("I420_10LE", BitDepth::Ten, PixelFormat::Yuv420),
        ("Y42B", BitDepth::Eight, PixelFormat::Yuv422),
        ("I422_10LE", BitDepth::Ten, PixelFormat::Yuv422),
        ("Y444", BitDepth::Eight, PixelFormat::Yuv444),
        ("Y444_10LE", BitDepth::Ten, PixelFormat::Yuv444),
        ("GRAY8", BitDepth::Eight, PixelFormat::Monochrome),
        ("GRAY10_LE32", BitDepth::Ten, PixelFormat::Monochrome),
    ];
    for (format, bit_depth, chroma) in formats {
        let caps = raw_caps(format, 65, 49);
        let info = info(&caps);
        let mut config = config(65, 49);
        config.bit_depth = bit_depth;
        config.chroma = chroma;
        if !matches!(chroma, PixelFormat::Yuv420 | PixelFormat::Yuv422) {
            config.content.chroma_sample_position = None;
        }
        for margin in [Some(0), Some(13), None] {
            let mut harness = encoder("", &caps);
            let mut pictures = Vec::new();
            for index in 0..10 {
                let (buffer, planes) = picture(&info, index, margin.unwrap_or_default());
                let buffer = if margin.is_some() {
                    buffer
                } else {
                    default_layout(&info, &buffer)
                };
                harness.push(buffer).unwrap();
                pictures.push(planes);
            }
            assert!(harness.push_event(gst::event::Eos::new()));
            let output = pull_all(&mut harness);
            assert_same(&output, &reference(&config, pictures, None));
            assert_eq!(decoded_sizes(&output), [(65, 49); 10], "{format}");
        }
    }
}

#[test]
fn the_rate_control_is_the_one_of_the_rust_encoder() {
    let caps = raw_caps("I420", 64, 48);
    let info = info(&caps);
    let buffered = "bitrate=300 buffer=800";
    for (properties, rate_control) in [
        (
            "rate-control=constant-qp qp=90".to_owned(),
            RateControlMode::ConstantQp { qp: 90 },
        ),
        ("crf=40".to_owned(), RateControlMode::Crf { crf: 40 }),
        (
            format!("rate-control=capped-crf crf=30 {buffered}"),
            RateControlMode::CappedCrf {
                crf: 30,
                max_bitrate_kbps: 300,
                buffer_ms: 800,
                initial_ms: 400,
            },
        ),
        (
            "rate-control=vbr bitrate=200".to_owned(),
            RateControlMode::Vbr { bitrate_kbps: 200 },
        ),
        (
            format!("rate-control=cbr {buffered} initial-buffer=100"),
            RateControlMode::Cbr {
                bitrate_kbps: 300,
                buffer_ms: 800,
                initial_ms: 100,
            },
        ),
    ] {
        let mut harness = encoder(&format!("{properties} threads=2"), &caps);
        let output = encode(&mut harness, &caps, 10);
        let mut config = config(64, 48);
        config.rate_control = rate_control;
        let pictures = (0..10).map(|index| picture(&info, index, 0).1).collect();
        assert_same(&output, &reference(&config, pictures, None));
        assert_eq!(decoded_sizes(&output), [(64, 48); 10], "{properties}");
    }
}

#[test]
fn the_stream_describes_the_colors_of_the_caps() {
    let caps = "video/x-raw,format=I420_10LE,width=64,height=48,framerate=25/1,\
                pixel-aspect-ratio=4/3,colorimetry=bt2100-pq,chroma-site=cosited,\
                mastering-display-info=\
                (string)35400:14600:8500:39850:6550:2300:15635:16450:10000000:50,\
                content-light-level=(string)1000:400";
    let mut hdr = config(64, 48);
    hdr.bit_depth = BitDepth::Ten;
    hdr.content.color_primaries = 9;
    hdr.content.transfer_characteristics = 16;
    hdr.content.matrix_coefficients = 9;
    hdr.content.chroma_sample_position = Some(ChromaSamplePosition::TopLeft);
    hdr.content.sample_aspect_ratio = Some((4, 3));
    // The caps give red first.
    hdr.content.mastering_display = Some(MasteringDisplay {
        primaries: [(8500, 39850), (6550, 2300), (35400, 14600)],
        white_point: (15635, 16450),
        luminance_max: 10_000_000,
        luminance_min: 50,
    });
    hdr.content.content_light_level = Some(ContentLightLevel {
        max_cll: 1000,
        max_fall: 400,
    });
    let full_range = raw_caps("I420_10LE", 64, 48).replace("bt709", "1:3:5:1");
    let mut full_range_config = config(64, 48);
    full_range_config.bit_depth = BitDepth::Ten;
    full_range_config.content.full_range = true;
    for (caps, config) in [(caps, hdr), (&full_range, full_range_config)] {
        let mut harness = encoder("", caps);
        let output = encode(&mut harness, caps, 2);
        let info = info(caps);
        let pictures = (0..2).map(|index| picture(&info, index, 0).1).collect();
        assert_same(&output, &reference(&config, pictures, None));
        assert_eq!(decoded_sizes(&output), [(64, 48); 2]);
    }
}

#[test]
fn rgb_input_becomes_the_identity_matrix() {
    for format in ["GBR", "GBR_10LE"] {
        let caps = format!("video/x-raw,format={format},width=32,height=32,framerate=25/1");
        let mut harness = encoder("qp=0 rate-control=constant-qp", &caps);
        let output = encode(&mut harness, &caps, 2);
        assert_eq!(decoded_sizes(&output), [(32, 32); 2]);
        let caps = harness.sinkpad().unwrap().current_caps().unwrap();
        let structure = caps.structure(0).unwrap();
        assert_eq!(structure.get::<&str>("chroma-format"), Ok("4:4:4"));
        assert_eq!(structure.get::<&str>("colorimetry"), Ok("sRGB"));
    }
}

#[test]
fn output_caps_describe_the_stream() {
    let caps = raw_caps("I420_10LE", 64, 48);
    let harness = encoder("", &caps);
    let caps = harness.sinkpad().unwrap().current_caps().unwrap();
    let expected = format!(
        "{UNITS},width=64,height=48,framerate=25/1,pixel-aspect-ratio=1/1,\
         interlace-mode=progressive,colorimetry=bt709,chroma-site=mpeg2,chroma-format=4:2:0,\
         bit-depth-luma=(uint)10,bit-depth-chroma=(uint)10"
    );
    assert!(
        caps.is_equal_fixed(&expected.parse::<gst::Caps>().unwrap()),
        "{caps}"
    );
}

#[test]
fn reordered_packets_have_increasing_decoding_timestamps() {
    let caps = raw_caps("I420", 64, 48);
    let mut harness = encoder(REORDER, &caps);
    let output = encode(&mut harness, &caps, 20);

    let mut config = config(64, 48);
    config
        .preset_overrides
        .push(("implicit_output".to_owned(), "1".to_owned()));
    let reorder = Encoder::new(config).unwrap().packet_delay().reorder;
    assert!(reorder > 0);

    let pts: Vec<_> = output.iter().map(|buffer| buffer.pts().unwrap()).collect();
    let dts: Vec<_> = output.iter().map(|buffer| buffer.dts().unwrap()).collect();
    assert!(!pts.is_sorted());
    // The base class moves the stream so that the first decoding timestamp is not negative.
    let expected: Vec<_> = (0..20).map(|index| FRAME * index).collect();
    assert_eq!(dts, expected);
    assert!(pts.iter().zip(&dts).all(|(pts, dts)| pts >= dts));
    let mut pts = pts;
    pts.sort();
    let expected: Vec<_> = (0..20)
        .map(|index| FRAME * (index + u64::from(reorder)))
        .collect();
    assert_eq!(pts, expected);
    // The segment moves too, so each picture keeps its running time.
    let pad = harness.sinkpad().unwrap();
    let event = pad.sticky_event::<gst::event::Segment>(0).unwrap();
    let segment = event.segment().downcast_ref::<gst::ClockTime>().unwrap();
    assert_eq!(segment.to_running_time(pts[0]), Some(gst::ClockTime::ZERO));
    assert_eq!(decoded_sizes(&output).len(), 20);
}

#[test]
fn repeated_and_unknown_timestamps_do_not_lose_pictures() {
    let caps = raw_caps("I420", 64, 48);
    let info = info(&caps);
    for properties in ["", REORDER] {
        for pts in [Some(FRAME), None] {
            let mut harness = encoder(properties, &caps);
            for index in 0..12 {
                let (mut buffer, _) = picture(&info, index, 0);
                buffer.get_mut().unwrap().set_pts(pts);
                harness.push(buffer).unwrap();
            }
            assert!(harness.push_event(gst::event::Eos::new()));
            assert_eq!(decoded_sizes(&pull_all(&mut harness)).len(), 12);
        }
    }
}

#[test]
fn a_key_unit_request_gives_a_keyframe() {
    use gst_video::{DownstreamForceKeyUnitEvent as Downstream, UpstreamForceKeyUnitEvent as Up};
    let caps = raw_caps("I420", 64, 48);
    let info = info(&caps);
    // For a request without a time, the base class sends its event with the next keyframe that
    // goes out. The first keyframe goes out with picture 19.
    let now = Up::builder().build();
    let later = Up::builder().running_time(FRAME * 9).build();
    let from_source = Downstream::builder().running_time(FRAME * 9).build();
    for (key, position, event) in [(21, 21, now), (9, 0, later), (9, 9, from_source)] {
        let mut harness = encoder("", &caps);
        let order = record(&harness);
        let mut pictures = Vec::new();
        for index in 0..30 {
            if index == position {
                assert!(if event.is_upstream() {
                    harness.push_upstream_event(event.clone())
                } else {
                    harness.push_event(event.clone())
                });
            }
            let (buffer, planes) = picture(&info, index, 0);
            harness.push(buffer).unwrap();
            pictures.push(planes);
        }
        assert!(harness.push_event(gst::event::Eos::new()));
        let output = pull_all(&mut harness);
        assert_same(&output, &reference(&config(64, 48), pictures, Some(key)));
        let keys = output
            .iter()
            .filter(|buffer| !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT))
            .map(|buffer| buffer.pts().unwrap());
        assert_eq!(
            keys.collect::<Vec<_>>(),
            [gst::ClockTime::ZERO, FRAME * key]
        );
        let mut expected: Vec<_> = (0..30).map(|index| format!("packet {index}")).collect();
        expected.insert(usize::try_from(key).unwrap(), "key unit".to_owned());
        assert_eq!(*order.lock().unwrap(), expected);
    }
}

#[test]
fn unsupported_settings_fail_at_negotiation() {
    let progressive = raw_caps("I420", 64, 48);
    let interlaced = format!("{progressive},interlace-mode=interleaved");
    let no_rate = progressive.replace("25/1", "0/1");
    let variable_rate = format!("{no_rate},max-framerate=30/1");
    let cases = [
        ("rate-control=vbr", &progressive, "bitrate"),
        ("rate-control=constant-qp qp=300", &progressive, "qp 300"),
        (
            "preset-overrides=lookahead_frames",
            &progressive,
            "no value",
        ),
        (
            "preset-overrides=no_such_field=1",
            &progressive,
            "no_such_field",
        ),
        ("lookahead=2", &progressive, "lookahead_frames"),
        ("low-delay=true lookahead=12", &progressive, "low-delay"),
        (
            "rate-control=cbr bitrate=100 buffer=500 initial-buffer=501",
            &progressive,
            "501",
        ),
        (
            "low-delay=true preset-overrides=lookahead_frames=12",
            &progressive,
            "low-delay",
        ),
        ("rate-control=cbr bitrate=100", &no_rate, "frame rate"),
        ("rate-control=cbr bitrate=100", &variable_rate, "frame rate"),
        ("", &interlaced, "interlaced"),
    ];
    for (properties, caps, expected) in cases {
        let harness = encoder(properties, caps);
        let errors: Vec<_> = messages(&harness)
            .iter()
            .filter_map(|message| match message.view() {
                gst::MessageView::Error(error) => Some(error.error().to_string()),
                _ => None,
            })
            .collect();
        assert!(
            !errors.is_empty() && errors.iter().all(|error| error.contains(expected)),
            "{properties}: {errors:?}"
        );
    }
}

#[test]
fn latency_is_the_delay_of_the_encoder() {
    for (properties, frames) in [("", 19), ("lookahead=24", 23), ("low-delay=true", 0)] {
        let caps = raw_caps("I420", 64, 48);
        let info = info(&caps);
        let mut harness = encoder(properties, &caps);
        let mut query = gst::query::Latency::new();
        let pad = harness.element().unwrap().static_pad("src").unwrap();
        assert!(pad.query(&mut query));
        let (is_live, minimum, _) = query.result();
        assert!(is_live);
        // The harness adds no latency.
        assert_eq!(minimum, FRAME * frames, "{properties}");
        let mut packets = 0;
        for index in 0..30 {
            harness.push(picture(&info, index, 0).0).unwrap();
            for buffer in pull_all(&mut harness) {
                let held = FRAME * index - buffer.pts().unwrap();
                assert!(held <= minimum, "{properties}: {held}");
                packets += 1;
            }
        }
        assert!(packets >= 30 - frames, "{properties}: {packets}");
    }

    // The maximum of a variable rate gives the shortest duration of a picture.
    let caps = raw_caps("I420", 64, 48).replace("25/1", "0/1,max-framerate=10/1");
    let harness = encoder("", &caps);
    let mut query = gst::query::Latency::new();
    let pad = harness.element().unwrap().static_pad("src").unwrap();
    assert!(pad.query(&mut query));
    assert_eq!(query.result().1, gst::ClockTime::from_mseconds(1900));
}

#[test]
fn new_caps_come_after_the_old_packets() {
    let (large, small) = (raw_caps("I420", 64, 48), raw_caps("I420", 32, 32));
    let mut harness = encoder("", &large);
    let order = record(&harness);
    let buffers = |caps, range: std::ops::Range<u64>| {
        let info = info(caps);
        range.map(move |index| picture(&info, index, 0).0)
    };
    for buffer in buffers(&large, 0..5) {
        harness.push(buffer).unwrap();
    }
    harness.set_src_caps_str(&small);
    let mut output = pull_all(&mut harness);
    assert_eq!(output.len(), 5);
    for buffer in buffers(&small, 5..8) {
        harness.push(buffer).unwrap();
    }
    assert!(harness.push_event(gst::event::Eos::new()));
    output.extend(pull_all(&mut harness));
    let pts: Vec<_> = output.iter().map(|buffer| buffer.pts().unwrap()).collect();
    assert_eq!(pts, (0..8).map(|index| FRAME * index).collect::<Vec<_>>());
    let mut expected: Vec<_> = (0..8).map(|index| format!("packet {index}")).collect();
    expected.insert(5, "width 32".to_owned());
    assert_eq!(*order.lock().unwrap(), expected);
    let sizes = decoded_sizes(&output);
    assert_eq!(sizes[..5], [(64, 48); 5]);
    assert_eq!(sizes[5..], [(32, 32); 3]);
}

#[test]
fn a_stop_during_a_caps_change_keeps_the_old_caps() {
    let caps = raw_caps("I420", 64, 48);
    let event = |caps: &str| gst::event::Caps::new(&caps.parse().unwrap());
    let mut harness = encoder("", &caps);
    let push = |harness: &mut Harness, range: std::ops::Range<u64>| {
        let pictures = range.map(|index| picture(&info(&caps), index, 0).0);
        let pictures: Vec<_> = pictures.collect();
        for picture in &pictures {
            harness.push(picture.clone()).unwrap();
        }
        pictures
    };
    // The element keeps no picture that it does not encode.
    let is_released = |mut pictures: Vec<gst::Buffer>| {
        let mut pictures = pictures.iter_mut();
        pictures.all(|picture| picture.get_mut().is_some())
    };
    let dropped = push(&mut harness, 0..5);
    // The next element does not take the old packets.
    let pad = harness.sinkpad().unwrap();
    pad.set_active(false).unwrap();
    harness.push_event(event(&raw_caps("I420", 32, 32)));
    assert!(is_released(dropped));
    pad.set_active(true).unwrap();
    harness.push_event(event(&caps));
    let encoded = push(&mut harness, 5..8);
    assert!(harness.push_event(gst::event::Eos::new()));
    assert!(is_released(encoded));
    let output = pull_all(&mut harness);
    let pts: Vec<_> = output.iter().map(|buffer| buffer.pts().unwrap()).collect();
    assert_eq!(pts, [5, 6, 7].map(|index| FRAME * index));
    assert_eq!(decoded_sizes(&output), [(64, 48); 3]);
    let caps = pad.current_caps().unwrap();
    assert_eq!(caps.structure(0).unwrap().get("width"), Ok(64));
}

#[test]
fn a_flush_drops_the_pictures_before_it() {
    let caps = raw_caps("I420", 64, 48);
    let info = info(&caps);
    let mut harness = encoder("", &caps);
    for index in 0..4 {
        harness.push(picture(&info, index, 0).0).unwrap();
    }
    assert_eq!(pull_all(&mut harness).len(), 0);
    assert!(harness.push_event(gst::event::FlushStart::new()));
    assert!(harness.push_event(gst::event::FlushStop::new(true)));
    let segment = gst::FormattedSegment::<gst::ClockTime>::new();
    assert!(harness.push_event(gst::event::Segment::new(&segment)));

    for index in 50..53 {
        harness.push(picture(&info, index, 0).0).unwrap();
    }
    assert!(harness.push_event(gst::event::Eos::new()));
    let output = pull_all(&mut harness);
    let pts: Vec<_> = output.iter().map(|buffer| buffer.pts().unwrap()).collect();
    assert_eq!(pts, [50, 51, 52].map(|index| FRAME * index));
    assert!(!output[0].flags().contains(gst::BufferFlags::DELTA_UNIT));
    assert_eq!(decoded_sizes(&output).len(), 3);
}

#[test]
fn a_buffer_without_a_complete_picture_is_an_error() {
    let caps = "video/x-raw,format=I420,width=64,height=64,framerate=25/1";
    let mut harness = common::harness("splotenc preset=10", caps);
    let result = harness.push(common::buffer(&[0; 100]));
    assert_eq!(result, Err(gst::FlowError::Error));
    let messages = common::messages(&harness);
    assert!(
        messages
            .iter()
            .any(|m| m.type_() == gst::MessageType::Error)
    );
}
