// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Decoded pictures without the padding of their buffers.

use gst_video::prelude::*;
use gst_video::{VideoFormat, VideoFrameRef, VideoInfo};
use splot_decode::{DataProps, Decoder, DecoderSettings, SendStatus};

#[derive(PartialEq, Eq)]
pub struct Shown {
    pub width: u32,
    pub height: u32,
    /// The visible samples of all planes, 10-bit samples as little-endian words.
    pub samples: Vec<u8>,
}

/// The pictures of the Rust decoder, and the unit that shows each of them.
pub fn reference(units: &[Vec<u8>]) -> Vec<(u64, Shown)> {
    reference_with(units, &DecoderSettings::default())
}

pub fn reference_with(units: &[Vec<u8>], settings: &DecoderSettings) -> Vec<(u64, Shown)> {
    let mut decoder = Decoder::new(*settings).unwrap();
    let mut pictures = Vec::new();
    let mut take = |decoder: &mut Decoder| {
        while let Some(picture) = decoder.get_picture().unwrap() {
            let mut samples = Vec::new();
            picture
                .decoded_frame()
                .unwrap()
                .for_each_visible_byte_chunk(picture.simd_backend(), |chunk| {
                    samples.extend_from_slice(chunk);
                });
            let shown = Shown {
                width: picture.width().try_into().unwrap(),
                height: picture.height().try_into().unwrap(),
                samples,
            };
            pictures.push((picture.provenance().display.user_data, shown));
        }
    };
    for (index, unit) in (0..).zip(units) {
        let props = DataProps::default().with_user_data(index);
        while decoder.send_data(unit, props).unwrap() == SendStatus::Full {
            take(&mut decoder);
        }
        take(&mut decoder);
    }
    decoder.drain();
    take(&mut decoder);
    pictures
}

/// The visible samples of a raw video buffer.
pub fn shown(buffer: &gst::BufferRef, info: &VideoInfo) -> Shown {
    let frame = VideoFrameRef::from_buffer_ref_readable(buffer, info).unwrap();
    let mut samples = Vec::new();
    for plane in 0..frame.n_planes() {
        let stride = usize::try_from(frame.plane_stride()[plane as usize]).unwrap();
        let width = frame.comp_width(plane) as usize;
        let rows = frame.plane_data(plane).unwrap().chunks(stride);
        for row in rows.take(frame.comp_height(plane) as usize) {
            if info.format() == VideoFormat::Gray10Le32 {
                let words = row
                    .as_chunks()
                    .0
                    .iter()
                    .map(|word| u32::from_le_bytes(*word));
                let row = words.flat_map(|word| [0, 10, 20].map(|shift| word >> shift & 0x3ff));
                for sample in row.take(width) {
                    samples.extend_from_slice(&u16::try_from(sample).unwrap().to_le_bytes());
                }
            } else {
                let bytes = width * usize::try_from(frame.comp_pstride(plane)).unwrap();
                samples.extend_from_slice(&row[..bytes]);
            }
        }
    }
    Shown {
        width: info.width(),
        height: info.height(),
        samples,
    }
}

pub fn sample_shown(sample: &gst::Sample) -> Shown {
    let info = VideoInfo::from_caps(sample.caps().unwrap()).unwrap();
    shown(sample.buffer().unwrap(), &info)
}
