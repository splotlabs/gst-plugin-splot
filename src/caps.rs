// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The caps that all elements share, and the conversion of AV2 stream properties to them.
//!
//! `video/x-av2` and its fields are a convention of this project. No `GStreamer` release defines
//! AV2 caps.

pub(crate) const MEDIA_TYPE: &str = "video/x-av2";

/// The raw formats for the layouts and bit depths of AV2.
#[cfg(any(feature = "decoder", feature = "encoder"))]
pub(crate) const RAW_FORMATS: [gst_video::VideoFormat; 10] = {
    use gst_video::VideoFormat as Format;
    [
        Format::I420,
        Format::I42010le,
        Format::Y42b,
        Format::I42210le,
        Format::Y444,
        Format::Y44410le,
        Format::Gbr,
        Format::Gbr10le,
        Format::Gray8,
        Format::Gray10Le32,
    ]
};

/// The duration of a picture in the latency when nothing gives the frame rate.
#[cfg(any(feature = "decoder", feature = "encoder"))]
pub(crate) const FALLBACK_PERIOD: gst::ClockTime =
    gst::ClockTime::from_nseconds(1_000_000_000 / 30);

/// The duration of a picture when the frame rate is constant. With a variable rate, `fps` is the
/// maximum.
#[cfg(any(feature = "decoder", feature = "encoder"))]
pub(crate) fn period(info: &gst_video::VideoInfo) -> Option<gst::ClockTime> {
    let rate = info.fps();
    let is_variable = info.flags().contains(gst_video::VideoFlags::VARIABLE_FPS);
    match (u64::try_from(rate.numer()), u64::try_from(rate.denom())) {
        (Ok(rate @ 1..), Ok(scale)) if !is_variable => Some(gst::ClockTime::SECOND * scale / rate),
        _ => None,
    }
}

/// Complete temporal units, one for each buffer.
pub(crate) fn units() -> gst::caps::Builder<gst::caps::NoFeature> {
    annexb().field("alignment", "tu")
}

/// A byte stream whose buffers can start and end at any position.
#[cfg(feature = "parser")]
pub(crate) fn byte_stream() -> gst::caps::Builder<gst::caps::NoFeature> {
    annexb().field("alignment", "none")
}

/// An IVF file with AV2 video. The `ivfparse` element of `GStreamer` takes `video/x-ivf`.
#[cfg(feature = "parser")]
pub(crate) fn ivf() -> gst::Caps {
    gst::Caps::new_empty_simple("video/x-av2-ivf")
}

#[cfg(feature = "parser")]
pub(crate) const IVF_FOURCC: &[u8; 4] = b"AV02";

pub(crate) fn annexb() -> gst::caps::Builder<gst::caps::NoFeature> {
    gst::Caps::builder(MEDIA_TYPE).field("stream-format", "annexb")
}

/// Sets the fields of the sample format.
#[cfg(any(feature = "parser", feature = "encoder"))]
pub(crate) fn set_samples(
    structure: &mut gst::StructureRef,
    bit_depth: u32,
    chroma_format: &'static str,
) {
    structure.set("bit-depth-luma", bit_depth);
    structure.set("chroma-format", chroma_format);
    if chroma_format == "4:0:0" {
        structure.remove_field("bit-depth-chroma");
    } else {
        structure.set("bit-depth-chroma", bit_depth);
    }
}

/// H.273 code points and range as colorimetry. `None` when the stream specifies nothing.
#[cfg(any(feature = "parser", feature = "decoder"))]
pub(crate) fn colorimetry(
    primaries: u8,
    transfer: u8,
    matrix: u8,
    full_range: bool,
) -> Option<gst_video::VideoColorimetry> {
    use gst_video::{VideoColorMatrix, VideoColorPrimaries, VideoColorRange};
    let primaries = VideoColorPrimaries::from_iso(primaries.into());
    let transfer = gst_video::VideoTransferFunction::from_iso(transfer.into());
    let matrix = VideoColorMatrix::from_iso(matrix.into());
    let known = full_range
        || primaries != VideoColorPrimaries::Unknown
        || transfer != gst_video::VideoTransferFunction::Unknown
        || matrix != VideoColorMatrix::Unknown;
    let range = if full_range {
        VideoColorRange::Range0_255
    } else {
        VideoColorRange::Range16_235
    };
    known.then(|| gst_video::VideoColorimetry::new(range, matrix, transfer, primaries))
}

/// `ci_chroma_sample_position_top` as a chroma site. The positions on the lower luma row have no
/// equivalent.
#[cfg(any(feature = "parser", feature = "decoder"))]
pub(crate) fn chroma_site(position: u32) -> Option<gst_video::VideoChromaSite> {
    use gst_video::VideoChromaSite as Site;
    match position {
        0 => Some(Site::H_COSITED),
        1 => Some(Site::NONE),
        2 => Some(Site::COSITED),
        3 => Some(Site::V_COSITED),
        _ => None,
    }
}

/// The frame rate of `timing_info()` when all pictures have the same duration.
#[cfg(any(feature = "parser", feature = "decoder"))]
pub(crate) fn frame_rate(
    units_in_tick: u32,
    time_scale: u32,
    ticks_per_picture_minus_1: Option<u32>,
) -> Option<gst::Fraction> {
    let duration = u64::from(units_in_tick) * (u64::from(ticks_per_picture_minus_1?) + 1);
    fraction(time_scale.into(), duration)
}

/// `numerator / denominator` when both fit a fraction and neither is zero.
#[cfg(any(feature = "parser", feature = "decoder"))]
pub(crate) fn fraction(numerator: u64, denominator: u64) -> Option<gst::Fraction> {
    let (mut a, mut b) = (numerator, denominator);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    if numerator == 0 || denominator == 0 {
        return None;
    }
    Some(gst::Fraction::new(
        i32::try_from(numerator / a).ok()?,
        i32::try_from(denominator / a).ok()?,
    ))
}
