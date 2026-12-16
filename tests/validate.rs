// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splotvalidate` posts the findings of the native validator and does not change the stream.

#![cfg(feature = "validator")]
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::{FIXTURES, UNITS, buffer, bytes, harness, messages, pull_all, timed_buffer, units};
use gst::prelude::*;
use gst_check::Harness;
use splot_encode::{Config, Encoder, SourceFrame};
use splot_parser::Obus;
use splot_parser::splot_core::span::ByteOffset;
use splot_parser::splot_core::types::ObuType;
use splot_validate::{
    Diagnostic, ValidationLimits, ValidationOptions, ValidationReport, Validator,
};

const NAME: &str = "syn-mlayer2-crossref-8bit.obu";

fn validator(properties: &str) -> Harness {
    harness(&format!("splotvalidate {properties}"), UNITS)
}

/// The structures that the element posted.
fn posted(harness: &Harness) -> Vec<gst::Structure> {
    messages(harness)
        .iter()
        .filter_map(|message| match message.view() {
            gst::MessageView::Element(element) => element.structure().map(ToOwned::to_owned),
            _ => None,
        })
        .collect()
}

fn expected(finding: &Diagnostic) -> gst::Structure {
    gst::Structure::builder("splot-diagnostic")
        .field("rule-id", &finding.rule_id)
        .field("severity", finding.severity.to_string().to_lowercase())
        .field_if_some("spec-section", finding.spec_section.as_ref())
        .field_if_some("byte-offset", finding.byte_offset.map(ByteOffset::get))
        .field_if_some(
            "bit-offset",
            finding.bit_offset.map(|bit| u32::from(bit.get())),
        )
        .field("message", &finding.message)
        .build()
}

fn run(properties: &str, units: &[Vec<u8>]) -> Vec<gst::Structure> {
    let mut harness = validator(properties);
    for unit in units {
        harness.push(buffer(unit)).unwrap();
    }
    assert!(harness.push_event(gst::event::Eos::new()));
    posted(&harness)
}

/// Variants of a fixture with one changed byte, which do not change the size of an OBU.
fn damaged() -> Vec<Vec<Vec<u8>>> {
    let units = units(NAME);
    let mut streams = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        for position in (3..unit.len()).step_by(11) {
            let mut stream = units.clone();
            stream[index][position] ^= 0x15;
            let sizes = |unit: &[u8]| {
                Obus::new(unit, ByteOffset::new(0))
                    .map(|obu| obu.map(|obu| obu.size).ok())
                    .collect::<Vec<_>>()
            };
            if sizes(unit) == sizes(&stream[index]) {
                streams.push(stream);
            }
        }
    }
    streams
}

/// A stream that ends with a multi-frame header and without the frame for it.
fn without_last_frame() -> Vec<Vec<u8>> {
    let mut config = Config::new(64, 64);
    config.multi_frame_header = true;
    let planes = [vec![90; 64 * 64], vec![128; 32 * 32], vec![128; 32 * 32]];
    let frame = SourceFrame::new(&config, 0, planes).unwrap();
    let mut encoder = Encoder::new(config).unwrap();
    encoder.send_frame(frame).unwrap();
    encoder.flush().unwrap();
    let mut unit = encoder.receive_packet().unwrap().unwrap().data;
    let header = Obus::new(&unit, ByteOffset::new(0))
        .map(Result::unwrap)
        .find(|obu| obu.header.obu_type == ObuType::MultiFrameHeader)
        .unwrap();
    let start = usize::try_from(header.prefix_span().start.get()).unwrap();
    let end = usize::try_from(header.offset.get()).unwrap() + header.size as usize;
    unit.extend_from_within(start..end);
    vec![unit]
}

fn native(units: &[Vec<u8>]) -> ValidationReport {
    Validator::new(false).validate_bytes(&units.concat())
}

#[test]
fn findings_are_the_ones_of_the_native_validator() {
    let mut streams: Vec<_> = FIXTURES.into_iter().map(units).collect();
    streams.extend(damaged());
    let mut errors = 0;
    for units in streams {
        let report = native(&units);
        let findings: Vec<_> = report.diagnostics.iter().map(expected).collect();
        errors += report.errors().count();
        for input in [units.clone(), vec![units.concat()]] {
            let mut output = run("max-diagnostics=4294967295", &input);
            let totals = output.pop().unwrap();
            assert_eq!(output, findings);

            assert_eq!(totals.name(), "splot-validation");
            assert_eq!(totals.get("completion"), Ok("end-of-stream"));
            assert_eq!(totals.get("acceptable"), Ok(report.is_conformant()));
            assert_eq!(totals.get("errors"), Ok(report.errors().count() as u64));
            assert_eq!(totals.get("warnings"), Ok(report.warnings().count() as u64));
            assert_eq!(totals.get("omitted"), Ok(0u64));
            assert_eq!(totals.get("checked-bytes"), Ok(units.concat().len() as u64));
            assert_eq!(totals.get("malformed-units"), Ok(0u64));
        }
    }
    assert!(errors > 0);
}

#[test]
fn a_truncated_unit_does_not_stop_the_checks() {
    let mut units = units(NAME);
    let half = units[1].len() / 2;
    units[1].truncate(half);
    // The native validator also continues after a damaged record of an IVF file.
    let mut file = b"DKIF\0\0\x20\0AV02".to_vec();
    file.resize(32, 0);
    for unit in &units {
        file.extend_from_slice(&u32::try_from(unit.len()).unwrap().to_le_bytes());
        file.extend_from_slice(&[0; 8]);
        file.extend_from_slice(unit);
    }
    let limits = ValidationLimits {
        max_unit_bytes: usize::MAX,
        max_obus: u64::MAX,
        max_diagnostics: usize::MAX,
    };
    let options = ValidationOptions::default();
    let native =
        Validator::new(false).validate_reader_with_evidence(&file[..], &options, limits, || false);

    let mut output = run("", &units);
    let totals = output.pop().unwrap();
    let rules = |structure: &gst::Structure| structure.get::<String>("rule-id").unwrap();
    let expected: Vec<_> = native.report.diagnostics.iter().map(expected).collect();
    assert_eq!(
        output.iter().map(rules).collect::<Vec<_>>(),
        expected.iter().map(rules).collect::<Vec<_>>()
    );
    assert_eq!(totals.get("malformed-units"), Ok(1u64));
    assert_eq!(totals.get("checked-obus"), Ok(native.coverage.checked_obus));
    assert_eq!(totals.get("errors"), Ok(native.counts.errors as u64));
    assert_eq!(totals.get("acceptable"), Ok(false));
}

#[test]
fn the_limit_applies_to_the_stream() {
    let stream = damaged()
        .into_iter()
        .max_by_key(|units| native(units).diagnostics.len())
        .unwrap();
    let all = native(&stream).diagnostics;
    assert!(all.len() > 2);
    for limit in [0, 1, 2] {
        let mut output = run(&format!("max-diagnostics={limit}"), &stream);
        let totals = output.pop().unwrap();
        let first: Vec<_> = all[..limit].iter().map(expected).collect();
        assert_eq!(output, first);
        assert_eq!(totals.get("omitted"), Ok((all.len() - limit) as u64));
    }
    assert_eq!(run("post-messages=false", &stream).len(), 0);
}

#[test]
fn a_failure_stops_the_stream() {
    let with_error = damaged()
        .into_iter()
        .find(|units| !native(units).is_conformant())
        .unwrap();
    let with_warning = without_last_frame();
    assert!(native(&with_warning).is_conformant());
    assert_eq!(native(&with_warning).warnings().count(), 1);
    let cases = [
        (&with_error, "", false),
        (&with_error, "fail-on-error=true", true),
        (&with_error, "fail-on-error=true post-messages=false", true),
        (&with_warning, "fail-on-error=true", false),
        (&with_warning, "fail-on-error=true strict=true", true),
        (&units(NAME), "fail-on-error=true strict=true", false),
    ];
    for (units, properties, must_fail) in cases {
        let mut harness = validator(properties);
        let result = units
            .iter()
            .try_for_each(|unit| harness.push(buffer(unit)).map(drop));
        assert!(must_fail || result.is_ok(), "{properties}");
        harness.push_event(gst::event::Eos::new());
        let messages = messages(&harness);
        let errors = messages
            .iter()
            .filter(|m| m.type_() == gst::MessageType::Error);
        assert_eq!(errors.count(), usize::from(must_fail), "{properties}");
        let totals = messages.iter().filter(|m| m.has_name("splot-validation"));
        let has_messages = !properties.contains("post-messages=false");
        assert_eq!(totals.count(), usize::from(has_messages), "{properties}");
    }
}

#[test]
fn buffers_pass_unchanged() {
    let mut harness = validator("");
    for (index, unit) in (0..).zip(&units(NAME)) {
        let mut input = timed_buffer(unit, index);
        {
            let input = input.get_mut().unwrap();
            input.set_dts(gst::ClockTime::from_mseconds(index));
            input.set_offset(index * 3);
            input.set_flags(gst::BufferFlags::DELTA_UNIT | gst::BufferFlags::MARKER);
        }
        let address = input.as_ptr();
        harness.push(input).unwrap();
        let output = harness.pull().unwrap();
        // The same buffer, thus also the same timing and flags.
        assert_eq!(output.as_ptr(), address);
        assert_eq!(bytes(&output), *unit);
        assert_eq!(
            output.pts(),
            Some(gst::ClockTime::from_mseconds(40 * index))
        );
        assert_eq!(output.dts(), Some(gst::ClockTime::from_mseconds(index)));
        assert_eq!(output.offset(), index * 3);
        let flags = gst::BufferFlags::DELTA_UNIT | gst::BufferFlags::MARKER;
        assert!(output.flags().contains(flags));
    }
}

#[test]
fn an_interrupted_stream_has_no_totals() {
    let units = units(NAME);
    let clean = run("", &units);
    let mut harness = validator("");
    let push = |harness: &mut Harness, units: &[Vec<u8>]| {
        for unit in units {
            harness.push(buffer(unit)).unwrap();
        }
    };

    push(&mut harness, &units[..1]);
    assert!(harness.push_event(gst::event::FlushStart::new()));
    assert!(harness.push_event(gst::event::FlushStop::new(true)));
    let segment = gst::FormattedSegment::<gst::ClockTime>::new();
    assert!(harness.push_event(gst::event::Segment::new(&segment)));
    assert_eq!(posted(&harness).len(), 0);

    push(&mut harness, &units[..1]);
    let mut discont = buffer(&units[0]);
    discont
        .get_mut()
        .unwrap()
        .set_flags(gst::BufferFlags::DISCONT);
    harness.push(discont).unwrap();
    push(&mut harness, &units[1..]);
    assert!(harness.push_event(gst::event::Eos::new()));
    assert_eq!(posted(&harness), clean);
    assert_eq!(pull_all(&mut harness).len(), 2 + units.len());

    // The end of the stream has its checks once.
    assert!(harness.push_event(gst::event::StreamStart::new("next")));
    assert_eq!(posted(&harness).len(), 0);
}

#[test]
fn a_new_stream_ends_the_previous_one() {
    let units = units(NAME);
    let mut harness = validator("");
    for unit in &units {
        harness.push(buffer(unit)).unwrap();
    }
    assert!(harness.push_event(gst::event::StreamStart::new("next")));
    assert_eq!(posted(&harness), run("", &units));
}

#[cfg(all(feature = "parser", feature = "encoder"))]
#[test]
fn pipelines_report_the_totals() {
    common::init();
    let location = common::path(NAME);
    let location = location.to_str().unwrap();
    let descriptions = [
        format!("filesrc location=\"{location}\" ! splotparse ! splotvalidate ! fakesink"),
        "videotestsrc num-buffers=12 ! video/x-raw,format=I420,width=64,height=48 \
         ! splotenc preset=10 ! splotvalidate strict=true fail-on-error=true ! fakesink"
            .to_owned(),
    ];
    for description in descriptions {
        let pipeline = gst::parse::launch(&description).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let bus = pipeline.bus().unwrap();
        let mut totals = None;
        for message in bus.iter_timed(30 * gst::ClockTime::SECOND) {
            match message.view() {
                gst::MessageView::Element(element) => {
                    totals = element.structure().map(ToOwned::to_owned);
                }
                gst::MessageView::Error(error) => panic!("{}: {:?}", error.error(), error.debug()),
                gst::MessageView::Eos(_) => break,
                _ => {}
            }
        }
        pipeline.set_state(gst::State::Null).unwrap();
        let totals = totals.unwrap();
        assert_eq!(totals.name(), "splot-validation");
        assert_eq!(totals.get("acceptable"), Ok(true), "{totals}");
        assert_eq!(totals.get("warnings"), Ok(0u64), "{totals}");
    }
}
