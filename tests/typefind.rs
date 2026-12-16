// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Detection of raw AV2 streams and IVF files.

#![cfg(feature = "parser")]
#![allow(clippy::unwrap_used)]

mod common;

use common::{BYTE_STREAM, FIXTURES, init, path, units};
use gst::TypeFindProbability as Probability;

fn detect(data: &[u8]) -> Option<(gst::Caps, Probability)> {
    gst_base::type_find_helper_for_data(gst::Object::NONE, data).ok()
}

fn is_av2(data: &[u8]) -> bool {
    detect(data).is_some_and(|(caps, _)| caps.structure(0).unwrap().name() == "video/x-av2")
}

#[test]
fn raw_streams_are_found_by_content() {
    init();
    for name in FIXTURES {
        let stream = units(name).concat();
        let (caps, probability) = detect(&stream).unwrap();
        assert_eq!(caps, BYTE_STREAM.parse::<gst::Caps>().unwrap(), "{name}");
        assert_eq!(probability, Probability::Likely, "{name}");
    }
}

#[test]
fn a_prefix_without_a_complete_sequence_header_is_not_a_match() {
    init();
    let stream = units("syn-2seq-crop-intra-64x64.obu").concat();
    // The delimiter has 2 bytes. The next OBU has its length in its first byte.
    let header_end = 2 + 1 + usize::from(stream[2]);
    for len in 0..stream.len() {
        assert_eq!(is_av2(&stream[..len]), len >= header_end, "{len} bytes");
    }
}

#[test]
fn other_formats_are_not_a_match() {
    init();
    let av1 = [
        0x0a, 0x0b, 0, 0, 0, 0x24, 0xcf, 0x7f, 0x0d, 0xbf, 0xff, 0x30, 0x08,
    ];
    let av1_sequence = [
        0x08, 0, 0, 0, 0x24, 0xcf, 0x7f, 0x0d, 0xbf, 0xff, 0x30, 0x08,
    ];
    let hevc = [
        0, 0, 0, 1, 0x40, 1, 0x0c, 1, 0xff, 0xff, 1, 0x60, 0, 0, 3, 0,
    ];
    let vp9 = [
        0x82, 0x49, 0x83, 0x42, 0, 0x09, 0xf0, 0x05, 0xf6, 0, 0x38, 0x24,
    ];
    let mut inputs = vec![
        [&[0x12, 0][..], &av1].concat(),
        [&[16, 15, 1, 0x10, 12][..], &av1_sequence].concat(),
        hevc.to_vec(),
        vp9.to_vec(),
        std::fs::read(path("syn-crop-intra-64x64-q80.ivf")).unwrap(),
        // Delimiters alone, an oversized length and a reserved header.
        [1, 8].repeat(100),
        [&[1, 8][..], &[0xff; 8], &[0x7f; 64]].concat(),
        [&[1, 8][..], &[5, 0xff, 0xff, 0, 0, 0]].concat(),
    ];
    // A sequence header with a damaged end.
    let mut damaged = units("syn-crop-intra-64x64-q80.ivf").concat();
    let end = 2 + usize::from(damaged[2]);
    damaged[end] = 0;
    inputs.push(damaged);
    for input in inputs {
        assert!(!is_av2(&input), "{input:02x?}");
    }
}

#[test]
fn only_ivf_files_with_av2_are_for_this_plugin() {
    init();
    let mut file = std::fs::read(path("syn-crop-intra-64x64-q80.ivf")).unwrap();
    let mut name = |fourcc: &[u8]| {
        file[8..12].copy_from_slice(fourcc);
        let (caps, _) = detect(&file).unwrap();
        caps.structure(0).unwrap().name().to_string()
    };
    assert_eq!(name(b"AV02"), "video/x-av2-ivf");
    for other in [b"VP80", b"VP90", b"AV01"] {
        assert_eq!(name(other), "video/x-ivf");
    }
}

#[test]
fn random_bytes_are_not_a_match() {
    init();
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    for _ in 0..20_000 {
        let mut data = [0; 64];
        for chunk in data.as_chunks_mut().0 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *chunk = state.to_le_bytes();
        }
        assert!(!is_av2(&data), "{data:02x?}");
    }
}
