// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The elements work together in complete pipelines.

#![cfg(all(feature = "parser", feature = "decoder", feature = "encoder"))]
#![allow(clippy::unwrap_used)]

mod common;

use common::picture::{Shown, reference, sample_shown};
use common::{
    BYTE_STREAM, FIXTURES, UNITS, appsink, bytes, collect, filesrc, init, launch, path, samples,
    timed_buffer, units,
};
use gst::prelude::*;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const SOURCE: &str = "video/x-raw,format=I420,width=640,height=360,framerate=30/1";
const LOSSLESS: &str = "splotenc preset=10 rate-control=constant-qp qp=0";
const PLAY_IVF: &str = "splotivfparse ! splotparse ! splotdec";

type Timed = (Option<gst::ClockTime>, Shown);

fn pictures(samples: &[gst::Sample]) -> Vec<Timed> {
    samples
        .iter()
        .map(|sample| (sample.buffer().unwrap().pts(), sample_shown(sample)))
        .collect()
}

fn packets(samples: &[gst::Sample]) -> Vec<(Option<gst::ClockTime>, Vec<u8>)> {
    samples
        .iter()
        .map(|sample| {
            let buffer = sample.buffer().unwrap();
            (buffer.pts(), bytes(buffer))
        })
        .collect()
}

/// A path in a directory that only this test uses.
fn temporary(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("gstsplot-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory.join(name)
}

#[test]
fn a_lossless_round_trip_gives_the_input() {
    let pipeline = launch(&format!(
        "videotestsrc num-buffers=60 pattern=ball ! {SOURCE} ! tee name=t \
         t. ! queue max-size-buffers=0 max-size-bytes=0 max-size-time=0 \
            ! appsink name=input sync=false \
         t. ! {LOSSLESS} ! splotdec ! appsink name=output sync=false"
    ));
    pipeline.set_state(gst::State::Playing).unwrap();
    let output = samples(&pipeline, &appsink(&pipeline, "output"));
    let input = samples(&pipeline, &appsink(&pipeline, "input"));
    pipeline.set_state(gst::State::Null).unwrap();
    assert_eq!(output.len(), 60);
    assert!(
        pictures(&output) == pictures(&input),
        "the pictures are different"
    );
    let caps = output[0].caps().unwrap();
    let source: gst::Caps = SOURCE.parse().unwrap();
    assert!(caps.can_intersect(&source), "{caps}");
}

#[test]
fn a_round_trip_gives_the_pictures_of_the_rust_decoder() {
    let pipeline = launch(&format!(
        "videotestsrc num-buffers=60 ! {SOURCE} ! splotenc preset=10 ! tee name=t \
         t. ! queue max-size-buffers=0 max-size-bytes=0 max-size-time=0 \
            ! appsink name=stream sync=false \
         t. ! queue ! splotdec ! appsink name=output sync=false"
    ));
    pipeline.set_state(gst::State::Playing).unwrap();
    let output = pictures(&samples(&pipeline, &appsink(&pipeline, "output")));
    let stream = packets(&samples(&pipeline, &appsink(&pipeline, "stream")));
    pipeline.set_state(gst::State::Null).unwrap();
    let (times, units): (Vec<_>, Vec<_>) = stream.into_iter().unzip();
    let expected = reference(&units).into_iter().map(|(_, shown)| shown);
    assert_eq!(output.len(), 60);
    assert!(output == times.into_iter().zip(expected).collect::<Vec<_>>());
}

#[test]
fn a_picture_goes_through_without_the_next_one() {
    for elements in ["splotdec", "splotparse ! splotdec"] {
        let pipeline = launch(&format!(
            "appsrc name=source format=time is-live=true \
             caps=video/x-raw,format=I420,width=64,height=64,framerate=25/1 \
             ! splotenc preset=10 low-delay=true ! {elements} ! appsink name=sink sync=false"
        ));
        let source = pipeline.by_name("source").unwrap();
        let source = source.downcast::<gst_app::AppSrc>().unwrap();
        let sink = appsink(&pipeline, "sink");
        pipeline.set_state(gst::State::Playing).unwrap();
        for index in 0..4 {
            source
                .push_buffer(timed_buffer(&[100; 6144], index))
                .unwrap();
            let sample = sink.try_pull_sample(60 * gst::ClockTime::SECOND).unwrap();
            let time = sample.buffer().unwrap().pts();
            assert_eq!(time, Some(40 * index * gst::ClockTime::MSECOND));
        }
        pipeline.set_state(gst::State::Null).unwrap();
    }
}

#[test]
fn reordered_packets_decode_in_presentation_order() {
    let encoder = "videotestsrc num-buffers=20 ! video/x-raw,format=I420_10LE,width=64,height=48 \
                   ! splotenc preset=10 preset-overrides=implicit_output=1";
    let packets: Vec<_> = packets(&collect(encoder))
        .into_iter()
        .map(|(pts, _)| pts)
        .collect();
    assert!(!packets.is_sorted());
    let output = collect(&format!("{encoder} ! splotdec"));
    let times: Vec<_> = pictures(&output).into_iter().map(|(pts, _)| pts).collect();
    let mut expected = packets;
    expected.sort();
    assert_eq!(times, expected);
}

#[test]
fn a_raw_file_plays_with_explicit_and_automatic_elements() {
    let location = temporary("round-trip.av2");
    let caps = "video/x-raw,format=I420,width=64,height=48,framerate=25/1";
    let source = format!("videotestsrc num-buffers=20 pattern=ball ! {caps}");
    let encoded = packets(&collect(&format!("{source} ! {LOSSLESS}")));
    let file: Vec<u8> = encoded.into_iter().flat_map(|(_, data)| data).collect();
    std::fs::write(&location, file).unwrap();

    let input: Vec<_> = collect(&source).iter().map(sample_shown).collect();
    let file = filesrc(&location);
    for elements in [
        "splotparse ! splotdec",
        "splotparse ! queue ! splotdec frame-delay=1",
        "parsebin ! splotdec",
        "decodebin",
        "decodebin3",
    ] {
        let output = collect(&format!("{file} ! {elements}"));
        let output: Vec<_> = output.iter().map(sample_shown).collect();
        assert!(output == input, "{elements}: {} pictures", output.len());
    }
    std::fs::remove_dir_all(location.parent().unwrap()).unwrap();
}

#[test]
fn files_play_as_in_the_rust_decoder() {
    for name in FIXTURES.into_iter().chain(["syn-bridge-celu-64x64.ivf"]) {
        let extension = std::path::Path::new(name).extension().unwrap();
        let parser = if extension == "ivf" {
            "splotivfparse ! splotparse"
        } else {
            "splotparse"
        };
        let file = filesrc(&path(name));
        let expected: Vec<_> = reference(&units(name))
            .into_iter()
            .map(|(_, shown)| shown)
            .collect();
        for elements in [&format!("{parser} ! splotdec"), "decodebin", "decodebin3"] {
            let output = collect(&format!("{file} ! {elements}"));
            let output: Vec<_> = output.iter().map(sample_shown).collect();
            assert!(
                output == expected,
                "{name}, {elements}: {} pictures",
                output.len()
            );
        }
    }
}

#[test]
fn hidden_pictures_of_a_file_get_regular_timestamps() {
    // A record has the timestamp of its first shown picture, also for the hidden pictures in it.
    for name in [
        "syn-masked-mono-128x96-q150.ivf",
        "syn-scaled-random-420-10bit-200x150-q200.ivf",
        "syn-tip-422-optflow-10bit-132x100-q160.ivf",
        "syn-warp-wedge-444-10bit-160x120-q180.ivf",
    ] {
        for frame_delay in [1, 4] {
            let file = filesrc(&path(name));
            let decoder = format!("splotdec frame-delay={frame_delay}");
            let output = collect(&format!("{file} ! splotivfparse ! splotparse ! {decoder}"));
            for (index, sample) in (0..).zip(&output) {
                let pts = sample.buffer().unwrap().pts().unwrap();
                let expected = gst::ClockTime::SECOND * index / 30;
                let difference = pts.absdiff(expected);
                assert!(
                    difference < gst::ClockTime::MSECOND,
                    "{name}, picture {index}: {pts}"
                );
            }
        }
    }
}

#[test]
fn automatic_playback_uses_each_element_once() {
    let raw = ["splotparse", "splotdec"];
    let ivf = ["splotivfparse", "splotparse", "splotdec"];
    for (name, expected) in [(FIXTURES[0], &raw[..]), (FIXTURES[4], &ivf[..])] {
        for element in ["decodebin", "decodebin3"] {
            let pipeline = launch(&format!(
                "{} ! {element} ! appsink name=sink sync=false",
                filesrc(&path(name))
            ));
            pipeline.set_state(gst::State::Playing).unwrap();
            samples(&pipeline, &appsink(&pipeline, "sink"));
            let mut found: Vec<_> = pipeline
                .iterate_recurse()
                .into_iter()
                .filter_map(|element| Some(element.unwrap().factory()?.name().to_string()))
                .filter(|name| name.starts_with("splot"))
                .collect();
            pipeline.set_state(gst::State::Null).unwrap();
            let mut expected = expected.to_vec();
            expected.sort_unstable();
            found.sort_unstable();
            assert_eq!(found, expected, "{name}, {element}");
        }
    }
}

#[test]
fn a_seek_gives_the_same_pictures_as_playback() {
    // A keyframe every 10 pictures. The duration of a picture is 40 ms.
    let location = temporary("seek.ivf");
    let source = "videotestsrc num-buffers=60 pattern=ball \
                  ! video/x-raw,format=I420,width=64,height=48,framerate=25/1";
    let encoded = collect(&format!(
        "{source} ! splotenc preset=10 keyframe-interval=10"
    ));
    let mut file = b"DKIF\0\0\x20\0AV02\x40\0\x30\0\x19\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0".to_vec();
    for (index, (_, packet)) in (0u64..).zip(packets(&encoded)) {
        file.extend_from_slice(&u32::try_from(packet.len()).unwrap().to_le_bytes());
        file.extend_from_slice(&index.to_le_bytes());
        file.extend_from_slice(&packet);
    }
    std::fs::write(&location, file).unwrap();

    let description = format!("{} ! {PLAY_IVF}", filesrc(&location));
    let all = pictures(&collect(&description));
    assert_eq!(all.len(), 60);
    let pipeline = launch(&format!(
        "{description} ! appsink name=sink sync=false max-buffers=2"
    ));
    let sink = appsink(&pipeline, "sink");
    pipeline.set_state(gst::State::Playing).unwrap();
    // The first seeks come while the decoder waits for the sink.
    for target in [0, 37, 10, 59, 5, 30] {
        for _ in 0..3 {
            sink.pull_sample().unwrap();
        }
        let time = 40 * target as u64 * gst::ClockTime::MSECOND;
        let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE;
        pipeline.seek_simple(flags, time).unwrap();
        let output = pictures(&samples(&pipeline, &sink));
        assert!(output == all[target..], "{target}: {}", output.len());
        pipeline.seek_simple(flags, gst::ClockTime::ZERO).unwrap();
    }
    pipeline.set_state(gst::State::Null).unwrap();
    std::fs::remove_dir_all(location.parent().unwrap()).unwrap();
}

#[test]
fn a_pipeline_stops_while_the_sink_is_blocked() {
    for elements in [
        "splotenc preset=10",
        "splotenc preset=10 ! splotdec",
        "splotenc preset=10 ! splotparse ! queue ! splotdec frame-delay=4",
    ] {
        let pipeline = launch(&format!(
            "videotestsrc ! {SOURCE} ! {elements} ! appsink name=sink sync=false max-buffers=1"
        ));
        let sink = appsink(&pipeline, "sink");
        for _ in 0..2 {
            pipeline.set_state(gst::State::Playing).unwrap();
            assert!(sink.try_pull_sample(60 * gst::ClockTime::SECOND).is_some());
            // The sink keeps one buffer, so all elements before it become blocked.
            std::thread::sleep(Duration::from_millis(300));
            let start = Instant::now();
            pipeline.set_state(gst::State::Null).unwrap();
            assert!(start.elapsed() < Duration::from_secs(10), "{elements}");
        }
    }
}

#[test]
fn a_new_size_goes_through_the_pipeline() {
    let source = |width, height| {
        format!(
            "videotestsrc num-buffers=12 ! video/x-raw,format=I420,width={width},height={height},\
             framerate=25/1 ! c."
        )
    };
    let output = collect(&format!(
        "{} {} concat name=c ! splotenc preset=10 ! splotparse ! splotdec",
        source(64, 48),
        source(96, 80)
    ));
    let widths: Vec<i32> = output
        .iter()
        .map(|sample| {
            sample
                .caps()
                .unwrap()
                .structure(0)
                .unwrap()
                .get("width")
                .unwrap()
        })
        .collect();
    assert_eq!(widths[..12], [64; 12]);
    assert_eq!(widths[12..], [96; 12]);
}

#[test]
fn caps_select_the_parser_only_where_it_is_necessary() {
    init();
    let template = |element: &str, pad: &str| {
        let factory = gst::ElementFactory::find(element).unwrap();
        let templates = factory.static_pad_templates();
        let template = templates.iter().find(|t| t.name_template() == pad);
        template.unwrap().caps()
    };
    let caps = |description: &str| description.parse::<gst::Caps>().unwrap();
    let encoded = template("splotenc", "src");
    assert!(encoded.can_intersect(&template("splotdec", "sink")));
    assert!(encoded.can_intersect(&template("splotparse", "sink")));
    assert!(template("splotparse", "src").can_intersect(&template("splotdec", "sink")));

    // The typefinder and the IVF parser give a stream without alignment.
    for stream in [caps(BYTE_STREAM), template("splotivfparse", "src")] {
        assert!(stream.can_intersect(&template("splotparse", "sink")));
        assert!(!stream.can_intersect(&template("splotdec", "sink")));
    }
    assert!(caps(UNITS).can_intersect(&template("splotdec", "sink")));
    let ivf = template("splotivfparse", "sink");
    assert!(!ivf.can_intersect(&caps("video/x-ivf")));
    for other in ["video/x-av1", "video/x-h265", "video/x-vp9"] {
        for element in ["splotparse", "splotdec", "splotivfparse"] {
            assert!(!template(element, "sink").can_intersect(&caps(other)));
        }
    }
}
